use crate::{MAX_DELAY_QUANTA, QUANTUM_SAMPLES};

const QUANTA_PER_SECOND: u64 = crate::PCM_RATE as u64 / QUANTUM_SAMPLES as u64;
const CLOCK_WINDOW: u64 = QUANTA_PER_SECOND * 10;
const PPM_SCALE: i32 = 1_000_000;
const MAX_DRIFT_PPM: i32 = 500;

pub(crate) struct Adaptive {
    min_delay: u8,
    delay: u8,
    automatic: bool,
    pending: i32,
    late: u32,
    gap: bool,
    quiet: u8,
    next_check: u64,
    clock_anchor: Option<(u64, u64)>,
    ppm: i32,
    phase: i32,
}

impl Adaptive {
    pub(crate) fn new(min_delay: u8, delay: u8, now: u64) -> Self {
        Self {
            min_delay,
            delay,
            automatic: true,
            pending: 0,
            late: 0,
            gap: false,
            quiet: 0,
            next_check: now + QUANTA_PER_SECOND,
            clock_anchor: None,
            ppm: 0,
            phase: 0,
        }
    }

    pub(crate) fn delay(&self) -> u8 {
        self.delay
    }

    pub(crate) fn automatic(&self) -> bool {
        self.automatic
    }

    pub(crate) fn ppm(&self) -> i32 {
        self.ppm
    }

    pub(crate) fn set_target(&mut self, fixed: Option<u8>, quantum: u64, started: bool) {
        let automatic = fixed.is_none();
        if self.automatic != automatic {
            self.late = 0;
            self.gap = false;
            self.quiet = 0;
            self.next_check = quantum + QUANTA_PER_SECOND;
        }
        self.automatic = automatic;
        if let Some(delay) = fixed {
            self.update_delay(delay, started);
        }
    }

    pub(crate) fn mark_gap(&mut self) {
        self.gap = true;
    }

    pub(crate) fn observe(&mut self, sample: u64, quantum: u64, late: bool) {
        if late {
            if self.automatic {
                self.late += 1;
            }
            return;
        }
        let (anchor_sample, anchor_quantum) = *self.clock_anchor.get_or_insert((sample, quantum));
        let elapsed = quantum - anchor_quantum;
        if elapsed >= CLOCK_WINDOW && sample > anchor_sample {
            let local_samples = i128::from(elapsed) * QUANTUM_SAMPLES as i128;
            let difference = i128::from(sample - anchor_sample) - local_samples;
            let observed = (difference * i128::from(PPM_SCALE) / local_samples)
                .clamp(i128::from(-MAX_DRIFT_PPM), i128::from(MAX_DRIFT_PPM))
                as i32;
            self.ppm = (self.ppm * 3 + observed) / 4;
            self.clock_anchor = Some((sample, quantum));
        }
    }

    pub(crate) fn advance(&mut self, quantum: u64, playing: bool) -> usize {
        if self.automatic && quantum >= self.next_check {
            self.next_check = quantum + QUANTA_PER_SECOND;
            if self.late >= 2 {
                self.update_delay((self.delay + 1).min(MAX_DELAY_QUANTA), playing);
                self.quiet = 0;
            } else if self.late == 0 && !self.gap && playing {
                self.quiet += 1;
                if self.quiet == 30 {
                    self.update_delay((self.delay - 1).max(self.min_delay), true);
                    self.quiet = 0;
                }
            } else {
                self.quiet = 0;
            }
            self.late = 0;
            self.gap = false;
        }

        if !playing {
            return QUANTUM_SAMPLES;
        }
        // Change the jitter delay by at most one sample per quantum, ahead of
        // the much slower correction driven by the sender's sample clock.
        if self.pending != 0 {
            let step = self.pending.signum();
            self.pending -= step;
            return (QUANTUM_SAMPLES as i32 - step) as usize;
        }
        self.phase += self.ppm * QUANTUM_SAMPLES as i32;
        let step = self.phase / PPM_SCALE;
        self.phase %= PPM_SCALE;
        (QUANTUM_SAMPLES as i32 + step) as usize
    }

    pub(crate) fn rebuffer(&mut self) {
        self.pending = 0;
        self.phase = 0;
        self.quiet = 0;
        self.clock_anchor = None;
    }

    fn update_delay(&mut self, delay: u8, playing: bool) {
        if playing {
            self.pending += (i32::from(delay) - i32::from(self.delay)) * QUANTUM_SAMPLES as i32;
        } else {
            self.pending = 0;
        }
        self.delay = delay;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_packets_raise_the_delay_and_sustained_clean_audio_releases_it() {
        let mut adaptive = Adaptive::new(1, 2, 0);
        adaptive.observe(0, 1, true);
        adaptive.observe(0, 2, true);
        assert_eq!(
            adaptive.advance(QUANTA_PER_SECOND, true),
            QUANTUM_SAMPLES - 1
        );
        assert_eq!(adaptive.delay(), 3);
        for second in 2..=31 {
            adaptive.advance(second * QUANTA_PER_SECOND, true);
        }
        assert_eq!(adaptive.delay(), 2);
    }

    #[test]
    fn a_faster_source_is_read_faster_than_the_local_output_clock() {
        let mut adaptive = Adaptive::new(1, 2, 0);
        adaptive.observe(0, 0, false);
        for window in 1..=8 {
            let elapsed = window * CLOCK_WINDOW;
            adaptive.observe(elapsed * 60 + window * 144, elapsed, false);
        }
        assert!((240..=300).contains(&adaptive.ppm()));
        let consumed: usize = (0..100).map(|_| adaptive.advance(0, true)).sum();
        assert!(consumed > 100 * QUANTUM_SAMPLES);
    }
}
