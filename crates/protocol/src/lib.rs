//! Wire format shared by the native and browser clients.

use std::{error::Error, fmt};

/// The sample rate of the mono PCM wire format.
pub const PCM_RATE: u32 = 48_000;
const HEADER_BYTES: usize = 13;
const VERSION: u8 = 1;

/// Frame duration agreed by both peers before sending PCM.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameDuration {
    /// 60 samples at 48 kHz.
    Ms1_25,
    /// 120 samples at 48 kHz.
    Ms2_5,
}

impl FrameDuration {
    /// Number of mono samples in a frame.
    pub const fn samples(self) -> usize {
        match self {
            Self::Ms1_25 => 60,
            Self::Ms2_5 => 120,
        }
    }
}

/// Maximum number of samples per PCM frame.
pub const MAX_FRAME_SAMPLES: usize = FrameDuration::Ms2_5.samples();
/// Maximum number of bytes in one PCM message.
pub const MAX_PACKET_BYTES: usize = HEADER_BYTES + MAX_FRAME_SAMPLES * 2;

/// A frame could not be encoded or decoded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PacketError {
    /// The frame size does not match the negotiated duration.
    Length,
    /// The wire version is unsupported.
    Version,
    /// The sample position is unaligned or does not match the sequence number.
    Position,
}

impl fmt::Display for PacketError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Length => "PCM frame does not match the negotiated duration",
            Self::Version => "unsupported PCM packet version",
            Self::Position => "invalid PCM packet sample position or sequence",
        })
    }
}

impl Error for PacketError {}

/// A mono, signed 16-bit PCM frame at 48 kHz.
pub struct PcmFrame {
    first_sample: u64,
    duration: FrameDuration,
    samples: [i16; MAX_FRAME_SAMPLES],
}

impl PcmFrame {
    /// Stores captured PCM on its sender's sample timeline.
    pub fn new(
        duration: FrameDuration,
        first_sample: u64,
        samples: &[i16],
    ) -> Result<Self, PacketError> {
        if samples.len() != duration.samples() {
            return Err(PacketError::Length);
        }
        if !first_sample.is_multiple_of(duration.samples() as u64) {
            return Err(PacketError::Position);
        }
        let mut frame = Self {
            first_sample,
            duration,
            samples: [0; MAX_FRAME_SAMPLES],
        };
        frame.samples[..samples.len()].copy_from_slice(samples);
        Ok(frame)
    }

    /// Reads one whole binary message using the negotiated duration.
    pub fn decode(duration: FrameDuration, bytes: &[u8]) -> Result<Self, PacketError> {
        if bytes.len() != HEADER_BYTES + duration.samples() * 2 {
            return Err(PacketError::Length);
        }
        let (&version, fields) = bytes.split_first().ok_or(PacketError::Length)?;
        if version != VERSION {
            return Err(PacketError::Version);
        }
        let (sequence, fields) = fields.split_first_chunk::<4>().ok_or(PacketError::Length)?;
        let (position, payload) = fields.split_first_chunk::<8>().ok_or(PacketError::Length)?;
        let first_sample = u64::from_be_bytes(*position);
        let frame_length = duration.samples() as u64;
        if !first_sample.is_multiple_of(frame_length)
            || u32::from_be_bytes(*sequence) != (first_sample / frame_length) as u32
        {
            return Err(PacketError::Position);
        }

        let mut samples = [0; MAX_FRAME_SAMPLES];
        for (sample, bytes) in samples.iter_mut().zip(payload.as_chunks::<2>().0) {
            *sample = i16::from_be_bytes(*bytes);
        }
        Ok(Self {
            first_sample,
            duration,
            samples,
        })
    }

    /// Writes version, a wrapping 32-bit sequence number, the 64-bit sample
    /// position, and PCM samples in network byte order into reusable storage.
    pub fn encode<'a>(&self, output: &'a mut [u8; MAX_PACKET_BYTES]) -> &'a [u8] {
        output[0] = VERSION;
        output[1..5].copy_from_slice(&(self.index() as u32).to_be_bytes());
        output[5..HEADER_BYTES].copy_from_slice(&self.first_sample.to_be_bytes());
        let end = HEADER_BYTES + self.duration.samples() * 2;
        for (bytes, sample) in output[HEADER_BYTES..end]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(self.samples())
        {
            *bytes = sample.to_be_bytes();
        }
        &output[..end]
    }

    /// Index on the sender's frame timeline, extended past the wire sequence wrap.
    pub fn index(&self) -> u64 {
        self.first_sample / self.duration.samples() as u64
    }

    /// First sample position on the sender's 48 kHz timeline.
    pub fn first_sample(&self) -> u64 {
        self.first_sample
    }

    /// The valid mono samples in the frame.
    pub fn samples(&self) -> &[i16] {
        &self.samples[..self.duration.samples()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_sequence_can_wrap_without_resetting_sample_position() {
        let duration = FrameDuration::Ms1_25;
        let position = (u64::from(u32::MAX) + 1) * duration.samples() as u64;
        let frame = PcmFrame::new(duration, position, &[-513; 60]).unwrap();
        let bytes = frame.encode(&mut [0; MAX_PACKET_BYTES]).to_vec();
        assert_eq!(&bytes[..5], &[1, 0, 0, 0, 0]);
        let decoded = PcmFrame::decode(duration, &bytes).unwrap();
        assert_eq!(decoded.first_sample(), position);
        assert_eq!(decoded.samples(), frame.samples());
    }

    #[test]
    fn pcm_rejects_wrong_duration_and_inconsistent_sequence() {
        let duration = FrameDuration::Ms2_5;
        let frame = PcmFrame::new(duration, 120, &[123; 120]).unwrap();
        let mut storage = [0; MAX_PACKET_BYTES];
        let bytes = frame.encode(&mut storage);
        assert!(matches!(
            PcmFrame::decode(FrameDuration::Ms1_25, bytes),
            Err(PacketError::Length)
        ));
        storage[4] = 7;
        assert!(matches!(
            PcmFrame::decode(duration, &storage),
            Err(PacketError::Position)
        ));
    }
}
