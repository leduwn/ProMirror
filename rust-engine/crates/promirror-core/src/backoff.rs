//! Exponential restart delay for a supervised helper process.

use std::time::Duration;

const FIRST: Duration = Duration::from_millis(500);
const MAX: Duration = Duration::from_secs(15);
/// A run at least this long counts as healthy and clears earlier failures.
const HEALTHY: Duration = Duration::from_secs(60);

#[derive(Default, Debug)]
pub struct RestartBackoff {
    failures: u32,
}

impl RestartBackoff {
    /// Delay before the next start, given how long the process that just ended had been up.
    pub fn next_delay(&mut self, uptime: Duration) -> Duration {
        if uptime >= HEALTHY {
            self.failures = 0;
        }
        let delay = FIRST.saturating_mul(1 << self.failures.min(8)).min(MAX);
        self.failures = self.failures.saturating_add(1);
        delay
    }

    pub fn failures(&self) -> u32 {
        self.failures
    }

    pub fn reset(&mut self) {
        self.failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_to_a_cap_and_clears_after_a_healthy_run() {
        let mut b = RestartBackoff::default();
        let ms: Vec<u128> = (0..8)
            .map(|_| b.next_delay(Duration::from_secs(1)).as_millis())
            .collect();
        assert_eq!(ms, [500, 1000, 2000, 4000, 8000, 15000, 15000, 15000]);
        assert_eq!(b.next_delay(Duration::from_secs(120)), FIRST);
    }

    #[test]
    fn never_overflows_after_thousands_of_failures() {
        let mut b = RestartBackoff::default();
        for _ in 0..10_000 {
            assert!(b.next_delay(Duration::ZERO) <= MAX);
        }
    }
}
