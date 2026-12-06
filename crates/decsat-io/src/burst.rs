//! How long a network source waits between a sender's bursts before it
//! hands the engine silence.
//!
//! rtl_tcp sends 256 KB at a time: 128 ms apart at 1.024 MS/s, about
//! 0.6 s at its lowest rates. Silence spliced into those gaps moves the
//! symbol timing (a 1200 Bd carrier never found a frame), so a read waits
//! the gap out. But while it waits, the engine does nothing else, so the
//! wait is held to what this sender's gaps need: 1.5 times its longest gap
//! of the last [`WINDOW`], between [`MIN_STALL`] and [`MAX_STALL`], and
//! [`MAX_STALL`] until a gap has been measured.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The longest a read waits for a flowing sender's next burst.
pub(crate) const MAX_STALL: Duration = Duration::from_secs(1);
/// The shortest such wait (a sender with no gaps to speak of).
const MIN_STALL: Duration = Duration::from_millis(250);
/// Gaps remembered this long.
const WINDOW: Duration = Duration::from_secs(10);
/// Shorter gaps (between the pieces of one burst) are not remembered.
const SMALL_GAP: Duration = Duration::from_millis(10);
/// The wait, in the longest recent gap.
const MARGIN: f64 = 1.5;

#[derive(Default)]
pub(crate) struct BurstClock {
    last: Option<Instant>,
    /// Gaps of [`SMALL_GAP`] or more: when each ended, and how long.
    gaps: VecDeque<(Instant, Duration)>,
    /// A gap between two arrivals has been measured.
    measured: bool,
}

impl BurstClock {
    /// Samples came now.
    pub(crate) fn data(&mut self) {
        self.data_at(Instant::now());
    }

    /// Whether a read should go on waiting for the next burst rather than
    /// hand back silence: samples have flowed, and the latest came less
    /// than [`BurstClock::stall`] ago.
    pub(crate) fn waiting(&self) -> bool {
        self.waiting_at(Instant::now())
    }

    fn data_at(&mut self, now: Instant) {
        if let Some(t) = self.last {
            let gap = now.saturating_duration_since(t);
            self.measured = true;
            if gap >= SMALL_GAP {
                self.gaps.push_back((now, gap));
            }
        }
        while self
            .gaps
            .front()
            .is_some_and(|&(t, _)| now.saturating_duration_since(t) > WINDOW)
        {
            self.gaps.pop_front();
        }
        self.last = Some(now);
    }

    fn waiting_at(&self, now: Instant) -> bool {
        self.last
            .is_some_and(|t| now.saturating_duration_since(t) < self.stall())
    }

    /// How long a read waits after the latest samples.
    pub(crate) fn stall(&self) -> Duration {
        if !self.measured {
            return MAX_STALL;
        }
        let longest = self.gaps.iter().map(|&(_, g)| g).max().unwrap_or_default();
        longest.mul_f64(MARGIN).clamp(MIN_STALL, MAX_STALL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn waits_out_a_senders_gaps_and_no_longer() {
        let t0 = Instant::now();
        let mut c = BurstClock::default();
        // Nothing yet: silence at once.
        assert!(!c.waiting_at(t0));
        // One burst: its gaps unknown, the longest wait.
        c.data_at(t0);
        assert_eq!(c.stall(), MAX_STALL);
        assert!(c.waiting_at(t0 + ms(900)));
        // rtl_tcp at 1 MS/s: pieces of a burst 1 ms apart, bursts 128 ms
        // apart. The wait is 1.5 of that, at least MIN_STALL.
        let mut t = t0;
        for _ in 0..20 {
            t += ms(128);
            c.data_at(t);
            for _ in 0..15 {
                t += ms(1);
                c.data_at(t);
            }
        }
        assert_eq!(c.stall(), MIN_STALL);
        assert!(c.waiting_at(t + ms(200)));
        assert!(!c.waiting_at(t + ms(300)));
        // Slow rtl_tcp: bursts 600 ms apart. Waited out, held to 1 s.
        t += ms(600);
        c.data_at(t);
        assert_eq!(c.stall(), ms(900));
        assert!(c.waiting_at(t + ms(650)));
        t += ms(1500);
        c.data_at(t);
        assert_eq!(c.stall(), MAX_STALL);
        // Gaps older than the window are forgotten.
        for _ in 0..200 {
            t += ms(100);
            c.data_at(t);
        }
        assert_eq!(c.stall(), MIN_STALL);
    }
}
