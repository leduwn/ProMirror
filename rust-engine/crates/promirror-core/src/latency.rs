//! One-way delay trend: how much later than its best recent case each frame arrives.
//!
//! The phone's clock and ours are not synchronised, so `arrival - pts` has an unknown constant
//! offset. Subtracting the smallest recent value removes that offset and leaves the time the
//! frame spent queued in the phone, on Wi-Fi and in TCP — the part that creeps up unnoticed.

const BUCKET_MS: f64 = 1_000.0;

/// `SECONDS` is how far back the best case is remembered.
pub struct DelayTrend<const SECONDS: usize> {
    mins: [f64; SECONDS],
    bucket: usize,
    bucket_start: f64,
    last_raw: Option<f64>,
    jump_ms: f64,
}

impl<const SECONDS: usize> DelayTrend<SECONDS> {
    /// A step larger than `jump_ms` means the sender paused or restarted its clock, not that the
    /// network got slower, so the best case is measured afresh.
    pub fn new(jump_ms: f64) -> Self {
        Self {
            mins: [f64::INFINITY; SECONDS],
            bucket: 0,
            bucket_start: 0.0,
            last_raw: None,
            jump_ms,
        }
    }

    /// Returns the queueing delay in ms for a frame stamped `pts_ms` that arrived at `arrival_ms`.
    pub fn record(&mut self, arrival_ms: f64, pts_ms: f64) -> f64 {
        let raw = arrival_ms - pts_ms;
        if self.last_raw.is_none_or(|last| (raw - last).abs() > self.jump_ms) {
            *self = Self { bucket_start: arrival_ms, ..Self::new(self.jump_ms) };
        }
        self.last_raw = Some(raw);
        // Bounded: after a long silence every bucket is stale, so one full lap is enough.
        for _ in 0..SECONDS {
            if arrival_ms - self.bucket_start < BUCKET_MS {
                break;
            }
            self.bucket_start += BUCKET_MS;
            self.bucket = (self.bucket + 1) % SECONDS;
            self.mins[self.bucket] = f64::INFINITY;
        }
        if arrival_ms - self.bucket_start >= BUCKET_MS {
            self.bucket_start = arrival_ms;
        }
        self.mins[self.bucket] = self.mins[self.bucket].min(raw);
        raw - self.mins.iter().copied().fold(f64::INFINITY, f64::min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_the_unknown_clock_offset_and_reports_queueing() {
        let mut t = DelayTrend::<30>::new(5_000.0);
        for i in 0..120 {
            let pts = i as f64 * 16.667;
            assert!(t.record(pts + 987_654.0, pts) < 1e-6);
        }
        let pts = 120.0 * 16.667;
        assert!((t.record(pts + 987_654.0 + 80.0, pts) - 80.0).abs() < 1e-6);
    }

    #[test]
    fn slow_clock_drift_is_not_reported_as_latency() {
        let mut t = DelayTrend::<30>::new(5_000.0);
        let mut worst = 0.0f64;
        for i in 0..60 * 60 * 60 {
            let pts = i as f64 * 16.667;
            worst = worst.max(t.record(pts * 1.00005, pts));
        }
        assert!(worst < 2.0, "50 ppm drift reported as {worst} ms");
    }

    #[test]
    fn a_restarted_sender_clock_resets_the_baseline() {
        let mut t = DelayTrend::<30>::new(5_000.0);
        t.record(100_000.0, 90_000.0);
        assert_eq!(t.record(100_016.0, 5.0), 0.0);
    }
}
