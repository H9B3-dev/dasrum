//! Fixed-memory PCM capture and playout for one local and up to four remote musicians.
//!
//! A host owns the engine on one thread, supplies incoming messages before each
//! render quantum, and adapts its device callbacks to 48 kHz mono PCM. It sends
//! emitted packets separately from the real-time device callback.

mod adaptive;
mod mixer;

use std::{error::Error, fmt};

use adaptive::Adaptive;
use mixer::MixerChannel;
pub use mixer::{Equalizer, PeerMix, StereoSample};
pub use protocol::{FrameDuration, MAX_PACKET_BYTES, PCM_RATE};
use protocol::{MAX_FRAME_SAMPLES, PacketError, PcmFrame};

/// Maximum number of remote musicians in one session.
pub const MAX_REMOTE_PEERS: usize = 4;
/// Samples delivered by each render call, in either packet mode.
pub const QUANTUM_SAMPLES: usize = FrameDuration::Ms1_25.samples();
const REORDER_SLOTS: usize = 32;
/// Largest local receive target, in 1.25 ms quanta.
pub const MAX_DELAY_QUANTA: u8 = 24;
const REBUFFER_AFTER_QUANTA: u64 = 24;

/// An invalid setting, peer slot, or received packet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EngineError {
    /// The delay is below one packet or above 30 ms.
    Delay,
    /// A volume, stereo pan or equalizer control is outside its range.
    Mix,
    /// The peer slot is outside the supported range.
    PeerSlot,
    /// The peer slot is disconnected.
    Disconnected,
    /// The message is invalid for the current PCM format.
    Packet(PacketError),
}

impl fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Delay => formatter.write_str("playout delay must be one packet to 30 ms"),
            Self::Mix => formatter.write_str("volume, pan or EQ is outside its supported range"),
            Self::PeerSlot => formatter.write_str("remote peer slot must be 0 through 3"),
            Self::Disconnected => formatter.write_str("remote peer slot is disconnected"),
            Self::Packet(error) => error.fmt(formatter),
        }
    }
}

impl Error for EngineError {}

/// Result of admitting a valid remote packet to its bounded reorder buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Arrival {
    /// Queued for a future render call.
    Queued,
    /// Already queued.
    Duplicate,
    /// Its playback deadline has passed.
    Late,
    /// Would exceed the bounded receive window.
    OutsideWindow,
}

/// Playout statistics accumulated while a peer occupies a slot.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PeerStats {
    /// Frames played with real input samples.
    pub played_frames: u64,
    /// Scheduled frames missing at their deadline.
    pub missing_frames: u64,
    /// Samples that needed concealment, including time spent rebuffering.
    pub concealed_samples: u64,
    /// Runs of consecutive missing frames.
    pub dropouts: u64,
    /// Packets that arrived after their playout deadline.
    pub late_packets: u64,
    /// Current receive buffer target in 1.25 ms units.
    pub target_delay_quanta: u8,
    /// Estimated parts per million by which the sender clock is faster.
    pub drift_ppm: i32,
}

/// Sample positions for an actual audio frame that started playing this quantum.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameTiming {
    /// First sample position on the sender timeline.
    pub source_sample: u64,
    /// First sample position on the local engine output timeline.
    pub output_sample: u64,
}

/// Local playout target for an individual remote musician.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceiveDelay {
    /// Grow or shrink the target based on the peer's late packets.
    Automatic,
    /// Use a fixed target in 1.25 ms quanta, retaining clock-drift compensation.
    Fixed(u8),
}

/// Creates PCM packets from arbitrary input block sizes using a fixed scratch buffer.
pub struct PcmCapture {
    duration: FrameDuration,
    first_sample: u64,
    pending: [i16; MAX_FRAME_SAMPLES],
    filled: usize,
    muted: bool,
}

impl PcmCapture {
    /// Creates a capture timeline starting at sample zero.
    pub fn new(duration: FrameDuration) -> Self {
        Self {
            duration,
            first_sample: 0,
            pending: [0; MAX_FRAME_SAMPLES],
            filled: 0,
            muted: false,
        }
    }

    /// Calls `emit` once per completed frame, in capture order. The message is
    /// borrowed for that call. The caller controls any copying or queueing.
    pub fn push(&mut self, mut samples: &[i16], mut emit: impl FnMut(&[u8])) {
        let frame_size = self.duration.samples();
        let mut packet = [0; MAX_PACKET_BYTES];
        while !samples.is_empty() {
            let count = samples.len().min(frame_size - self.filled);
            let (part, remaining) = samples.split_at(count);
            let pending = &mut self.pending[self.filled..self.filled + count];
            if self.muted {
                pending.fill(0);
            } else {
                pending.copy_from_slice(part);
            }
            self.filled += count;
            samples = remaining;
            if self.filled == frame_size {
                // Capture starts at zero and advances by one full frame each time.
                let Ok(frame) = PcmFrame::new(
                    self.duration,
                    self.first_sample,
                    &self.pending[..frame_size],
                ) else {
                    return;
                };
                emit(frame.encode(&mut packet));
                self.filled = 0;
                self.first_sample += frame_size as u64;
            }
        }
    }
}

/// Local capture plus a four-peer playout mixer. All peers use the session format.
pub struct PcmEngine {
    duration: FrameDuration,
    delay_quanta: u8,
    adaptive: bool,
    output_quantum: u64,
    peers: [Option<Peer>; MAX_REMOTE_PEERS],
    capture: PcmCapture,
    output_muted: bool,
}

impl PcmEngine {
    /// Creates a session with a receive delay in units of 1.25 ms.
    pub fn new(duration: FrameDuration, delay_quanta: u8) -> Result<Self, EngineError> {
        let frame_quanta = duration.samples() / QUANTUM_SAMPLES;
        if !(frame_quanta as u8..=MAX_DELAY_QUANTA).contains(&delay_quanta) {
            return Err(EngineError::Delay);
        }
        Ok(Self {
            duration,
            delay_quanta,
            adaptive: false,
            output_quantum: 0,
            peers: std::array::from_fn(|_| None),
            capture: PcmCapture::new(duration),
            output_muted: false,
        })
    }

    /// Creates a session that adjusts each peer's buffer and recovers its clock.
    pub fn new_adaptive(duration: FrameDuration, delay_quanta: u8) -> Result<Self, EngineError> {
        let mut engine = Self::new(duration, delay_quanta)?;
        engine.adaptive = true;
        Ok(engine)
    }

    /// Connects or disconnects a remote slot. Reconnecting clears its old timeline.
    pub fn set_connected(&mut self, slot: usize, connected: bool) -> Result<(), EngineError> {
        let peer = self.peers.get_mut(slot).ok_or(EngineError::PeerSlot)?;
        if connected {
            peer.get_or_insert_with(|| {
                let min_delay = (self.duration.samples() / QUANTUM_SAMPLES) as u8;
                let adaptive = self
                    .adaptive
                    .then(|| Adaptive::new(min_delay, self.delay_quanta, self.output_quantum));
                Peer::new(self.delay_quanta, adaptive)
            });
        } else {
            *peer = None;
        }
        Ok(())
    }

    /// Packetizes local input. The same emitted packet can be sent to all peers.
    pub fn capture(&mut self, samples: &[i16], emit: impl FnMut(&[u8])) {
        self.capture.push(samples, emit);
    }

    /// Replaces local microphone audio with silence, keeping the outgoing clock.
    pub fn set_microphone_muted(&mut self, muted: bool) {
        self.capture.muted = muted;
        if muted {
            self.capture.pending[..self.capture.filled].fill(0);
        }
    }

    /// Silences the local output without pausing playback or capture.
    pub fn set_output_muted(&mut self, muted: bool) {
        self.output_muted = muted;
    }

    /// Reads the mix controls for a connected peer.
    pub fn peer_mix(&self, slot: usize) -> Option<PeerMix> {
        Some(self.peers.get(slot)?.as_ref()?.mixer.settings)
    }

    /// Changes how a connected peer sounds on this device.
    pub fn set_peer_mix(&mut self, slot: usize, settings: PeerMix) -> Result<(), EngineError> {
        self.peer_mut(slot)?.mixer.configure(settings)
    }

    /// Returns the mode of this listener's receive buffer for a connected peer.
    pub fn receive_delay(&self, slot: usize) -> Option<ReceiveDelay> {
        let peer = self.peers.get(slot)?.as_ref()?;
        if peer.adaptive.as_ref().is_some_and(Adaptive::automatic) {
            Some(ReceiveDelay::Automatic)
        } else {
            Some(ReceiveDelay::Fixed(peer.stats.target_delay_quanta))
        }
    }

    /// Changes the local receive target mode for one connected peer.
    pub fn set_receive_delay(
        &mut self,
        slot: usize,
        mode: ReceiveDelay,
    ) -> Result<(), EngineError> {
        let min = (self.duration.samples() / QUANTUM_SAMPLES) as u8;
        let quantum = self.output_quantum;
        let fixed = match mode {
            ReceiveDelay::Automatic => None,
            ReceiveDelay::Fixed(delay) if (min..=MAX_DELAY_QUANTA).contains(&delay) => Some(delay),
            ReceiveDelay::Fixed(_) => return Err(EngineError::Delay),
        };
        let peer = self.peer_mut(slot)?;
        let previous = peer.stats.target_delay_quanta;
        let started = peer
            .playback
            .as_ref()
            .is_some_and(|playback| playback.started);
        let controller = peer
            .adaptive
            .get_or_insert_with(|| Adaptive::new(min, previous, quantum));
        controller.set_target(fixed, quantum, started);
        let target = controller.delay();
        if let Some(playback) = &mut peer.playback
            && !started
        {
            playback.start_quantum = playback
                .start_quantum
                .saturating_add_signed(i64::from(target) - i64::from(previous))
                .max(quantum);
        }
        peer.stats.target_delay_quanta = target;
        Ok(())
    }

    /// Validates and queues one binary message from a connected peer.
    pub fn receive(&mut self, slot: usize, packet: &[u8]) -> Result<Arrival, EngineError> {
        let quantum = self.output_quantum;
        let duration = self.duration;
        let peer = self.peer_mut(slot)?;
        let frame = PcmFrame::decode(duration, packet).map_err(EngineError::Packet)?;
        let frame_quanta = duration.samples() / QUANTUM_SAMPLES;
        let delay = u64::from(peer.stats.target_delay_quanta);
        let source_sample = frame.first_sample();
        let arrival = peer.queue(frame, quantum + delay, delay / frame_quanta as u64);
        if arrival == Arrival::Late {
            peer.stats.late_packets += 1;
        }
        if let Some(adaptive) = &mut peer.adaptive
            && matches!(arrival, Arrival::Queued | Arrival::Late)
        {
            adaptive.observe(source_sample, quantum, arrival == Arrival::Late);
        }
        Ok(arrival)
    }

    /// Renders a mono fold-down of the next 60 samples.
    pub fn render(
        &mut self,
        output: &mut [i16; QUANTUM_SAMPLES],
    ) -> [Option<FrameTiming>; MAX_REMOTE_PEERS] {
        let (mix, timing) = self.mix();
        for (output, [left, right]) in output.iter_mut().zip(mix) {
            *output = ((left + right) * 0.5) as i16;
        }
        timing
    }

    /// Renders the next 60 stereo frames, saturating the summed PCM output.
    pub fn render_stereo(
        &mut self,
        output: &mut [StereoSample; QUANTUM_SAMPLES],
    ) -> [Option<FrameTiming>; MAX_REMOTE_PEERS] {
        let (mix, timing) = self.mix();
        for (output, frames) in output.iter_mut().zip(mix) {
            *output = frames.map(|sample| sample as i16);
        }
        timing
    }

    fn mix(
        &mut self,
    ) -> (
        [[f32; 2]; QUANTUM_SAMPLES],
        [Option<FrameTiming>; MAX_REMOTE_PEERS],
    ) {
        let mut mix = [[0.0; 2]; QUANTUM_SAMPLES];
        let frame_samples = self.duration.samples();
        let timing = self.peers.each_mut().map(|peer| {
            peer.as_mut().and_then(|peer| {
                let mut source = [0; QUANTUM_SAMPLES];
                let timing = peer.render(self.output_quantum, frame_samples, &mut source);
                peer.mixer.mix(&source, &mut mix);
                timing
            })
        });
        self.output_quantum += 1;
        if self.output_muted {
            mix.fill([0.0; 2]);
        }
        (mix, timing)
    }

    /// Returns the statistics of a connected remote peer.
    pub fn stats(&self, slot: usize) -> Option<PeerStats> {
        self.peers.get(slot)?.as_ref().map(|peer| peer.stats)
    }

    fn peer_mut(&mut self, slot: usize) -> Result<&mut Peer, EngineError> {
        self.peers
            .get_mut(slot)
            .ok_or(EngineError::PeerSlot)?
            .as_mut()
            .ok_or(EngineError::Disconnected)
    }
}

struct Playback {
    next_frame: u64,
    start_quantum: u64,
    started: bool,
}

struct Peer {
    queue: [Option<PcmFrame>; REORDER_SLOTS],
    playback: Option<Playback>,
    oldest_frame: u64,
    current: Option<PcmFrame>,
    offset: usize,
    missing_samples: u64,
    fade_in_samples: usize,
    previous_sample: i16,
    stats: PeerStats,
    adaptive: Option<Adaptive>,
    mixer: MixerChannel,
}

impl Peer {
    fn new(delay: u8, adaptive: Option<Adaptive>) -> Self {
        Self {
            queue: std::array::from_fn(|_| None),
            playback: None,
            oldest_frame: 0,
            current: None,
            offset: 0,
            missing_samples: 0,
            fade_in_samples: 0,
            previous_sample: 0,
            stats: PeerStats {
                target_delay_quanta: delay,
                ..PeerStats::default()
            },
            adaptive,
            mixer: MixerChannel::default(),
        }
    }

    fn queue(&mut self, frame: PcmFrame, start_at: u64, startup_reorder: u64) -> Arrival {
        let index = frame.index();
        if index < self.oldest_frame {
            return Arrival::Late;
        }
        let playback = self.playback.get_or_insert(Playback {
            next_frame: index,
            start_quantum: start_at,
            started: false,
        });
        if index < playback.next_frame
            && (playback.started || playback.next_frame - index > startup_reorder)
        {
            return Arrival::Late;
        }
        if index >= playback.next_frame && index - playback.next_frame >= REORDER_SLOTS as u64 {
            return Arrival::OutsideWindow;
        }
        let slot = &mut self.queue[slot_index(index)];
        if let Some(queued) = slot {
            return if queued.index() == index {
                Arrival::Duplicate
            } else {
                Arrival::OutsideWindow
            };
        }
        playback.next_frame = playback.next_frame.min(index);
        *slot = Some(frame);
        Arrival::Queued
    }

    fn render(
        &mut self,
        quantum: u64,
        frame_samples: usize,
        output: &mut [i32; QUANTUM_SAMPLES],
    ) -> Option<FrameTiming> {
        let playing = self
            .playback
            .as_ref()
            .is_some_and(|p| quantum >= p.start_quantum);
        let count = if let Some(adaptive) = &mut self.adaptive {
            let count = adaptive.advance(quantum, playing);
            self.stats.target_delay_quanta = adaptive.delay();
            self.stats.drift_ppm = adaptive.ppm();
            count
        } else {
            QUANTUM_SAMPLES
        };
        if !playing {
            if self.missing_samples > 0 {
                self.stats.concealed_samples += QUANTUM_SAMPLES as u64;
            }
            return None;
        }

        let mut timing = None;
        let mut adjusted = [0; QUANTUM_SAMPLES + 1];
        let source = if count == QUANTUM_SAMPLES {
            &mut output[..]
        } else {
            &mut adjusted[..count]
        };
        let mut index = 0;
        while index < count {
            if self.offset == 0
                && let Some(first_sample) = self.next_frame()
            {
                timing.get_or_insert(FrameTiming {
                    source_sample: first_sample,
                    output_sample: quantum * QUANTUM_SAMPLES as u64
                        + (index * QUANTUM_SAMPLES / count) as u64,
                });
            }
            let Some(playback) = &mut self.playback else {
                self.stats.concealed_samples += (count - index) as u64;
                break;
            };
            playback.started = true;
            let span = (count - index).min(frame_samples - self.offset);
            self.consume_span(&mut source[index..index + span]);
            index += span;
            self.offset += span;
            if self.offset == frame_samples {
                self.offset = 0;
            }
        }

        if count != QUANTUM_SAMPLES {
            // Spread a one-sample correction through the block with linear
            // interpolation so the playout cursor never jumps a full frame.
            for (index, output) in output.iter_mut().enumerate() {
                let position = index * (count - 1);
                let left = position / (QUANTUM_SAMPLES - 1);
                let right = (left + 1).min(count - 1);
                let fraction = (position % (QUANTUM_SAMPLES - 1)) as i32;
                *output = adjusted[left]
                    + (adjusted[right] - adjusted[left]) * fraction / (QUANTUM_SAMPLES - 1) as i32;
            }
        }
        timing
    }

    fn next_frame(&mut self) -> Option<u64> {
        let playback = self.playback.as_mut()?;
        let slot = &mut self.queue[slot_index(playback.next_frame)];
        self.current = slot.take_if(|frame| frame.index() == playback.next_frame);
        playback.next_frame += 1;
        self.oldest_frame = playback.next_frame;
        if let Some(frame) = &self.current {
            self.stats.played_frames += 1;
            if self.missing_samples > 0 {
                self.fade_in_samples = QUANTUM_SAMPLES;
                self.missing_samples = 0;
            }
            Some(frame.first_sample())
        } else {
            if let Some(adaptive) = &mut self.adaptive {
                adaptive.mark_gap();
            }
            if self.missing_samples >= REBUFFER_AFTER_QUANTA * QUANTUM_SAMPLES as u64 {
                self.playback = None;
                self.queue.fill_with(|| None);
                if let Some(adaptive) = &mut self.adaptive {
                    adaptive.rebuffer();
                }
            } else {
                self.stats.missing_frames += 1;
                self.stats.dropouts += u64::from(self.missing_samples == 0);
            }
            None
        }
    }

    fn consume_span(&mut self, output: &mut [i32]) {
        if let Some(frame) = &self.current {
            let samples = &frame.samples()[self.offset..self.offset + output.len()];
            let fade = self.fade_in_samples.min(output.len());
            let (ramp, steady) = output.split_at_mut(fade);
            let gain = QUANTUM_SAMPLES - self.fade_in_samples + 1;
            for (index, (dst, &sample)) in ramp.iter_mut().zip(samples).enumerate() {
                *dst = i32::from(sample) * (gain + index) as i32 / QUANTUM_SAMPLES as i32;
            }
            for (dst, &sample) in steady.iter_mut().zip(&samples[fade..]) {
                *dst = i32::from(sample);
            }
            if let Some(&last) = samples.last() {
                self.previous_sample = last;
            }
            self.fade_in_samples -= fade;
        } else {
            let remaining = (QUANTUM_SAMPLES as u64).saturating_sub(self.missing_samples) as usize;
            let ramp_len = remaining.min(output.len());
            self.stats.concealed_samples += output.len() as u64;
            self.missing_samples += output.len() as u64;
            let (ramp, silence) = output.split_at_mut(ramp_len);
            for (index, dst) in ramp.iter_mut().enumerate() {
                *dst = i32::from(self.previous_sample) * (remaining - index - 1) as i32
                    / QUANTUM_SAMPLES as i32;
            }
            silence.fill(0);
        }
    }
}

fn slot_index(frame_index: u64) -> usize {
    (frame_index % REORDER_SLOTS as u64) as usize
}

#[cfg(test)]
mod tests;
