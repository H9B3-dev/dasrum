use crate::{EngineError, PCM_RATE};

/// A front-left and front-right PCM sample pair.
pub type StereoSample = [i16; 2];

/// Three broad equalizer bands. Gains are in dB and range from -12 to +12.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Equalizer {
    /// Low frequencies, below roughly 250 Hz.
    pub low_db: f32,
    /// Midrange frequencies.
    pub mid_db: f32,
    /// High frequencies, above roughly 4 kHz.
    pub high_db: f32,
}

/// How a remote musician is heard on this engine's local output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PeerMix {
    /// Linear gain from 0 (silent) to 2, with 1 as unity.
    pub volume: f32,
    /// Stereo position from -1 (left) to 1 (right), with 0 at center.
    pub pan: f32,
    /// Silences this peer locally while keeping its playout clock running.
    pub muted: bool,
    /// Tone controls on the signal before local mixing.
    pub equalizer: Equalizer,
}

impl Default for PeerMix {
    fn default() -> Self {
        Self {
            volume: 1.0,
            pan: 0.0,
            muted: false,
            equalizer: Equalizer::default(),
        }
    }
}

pub(crate) struct MixerChannel {
    pub(crate) settings: PeerMix,
    gain: [f32; 2],
    eq_adjustment: [f32; 3],
    smoothing: [f32; 2],
    filtered: [f32; 2],
}

impl Default for MixerChannel {
    fn default() -> Self {
        Self {
            settings: PeerMix::default(),
            gain: [1.0; 2],
            eq_adjustment: [0.0; 3],
            smoothing: [0.0; 2],
            filtered: [0.0; 2],
        }
    }
}

impl MixerChannel {
    pub(crate) fn configure(&mut self, settings: PeerMix) -> Result<(), EngineError> {
        let db = [
            settings.equalizer.low_db,
            settings.equalizer.mid_db,
            settings.equalizer.high_db,
        ];
        if !(0.0..=2.0).contains(&settings.volume)
            || !(-1.0..=1.0).contains(&settings.pan)
            || !db.iter().all(|value| (-12.0..=12.0).contains(value))
        {
            return Err(EngineError::Mix);
        }
        self.settings = settings;
        let volume = if settings.muted { 0.0 } else { settings.volume };
        self.gain = [
            volume * (1.0 - settings.pan.max(0.0)),
            volume * (1.0 + settings.pan.min(0.0)),
        ];
        self.eq_adjustment = db.map(|gain| 10.0_f32.powf(gain / 20.0) - 1.0);
        self.smoothing =
            [250.0, 4_000.0].map(|hz| 1.0 - (-std::f32::consts::TAU * hz / PCM_RATE as f32).exp());
        Ok(())
    }

    pub(crate) fn mix<const N: usize>(&mut self, source: &[i32; N], output: &mut [[f32; 2]; N]) {
        let [left, right] = self.gain;
        let [bass, mids, highs] = self.eq_adjustment;
        if self.eq_adjustment == [0.0; 3] {
            if self.gain != [0.0; 2] {
                for (&sample, [out_left, out_right]) in source.iter().zip(output) {
                    *out_left += sample as f32 * left;
                    *out_right += sample as f32 * right;
                }
            }
            return;
        }
        for (&sample, [out_left, out_right]) in source.iter().zip(output) {
            let sample = sample as f32;
            let [low, low_mid] = &mut self.filtered;
            *low += self.smoothing[0] * (sample - *low);
            *low_mid += self.smoothing[1] * (sample - *low_mid);
            let sample =
                sample + (*low * bass + (*low_mid - *low) * mids + (sample - *low_mid) * highs);
            *out_left += sample * left;
            *out_right += sample * right;
        }
    }
}
