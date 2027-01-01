//! Decides when each decoded frame is handed to the display.
//!
//! The desktop compositor samples a window once per refresh, so two frames presented inside the
//! same refresh show only the second one, and the next refresh often repeats it: a visible
//! stutter even though every frame arrived. The pacer presents a frame at once whenever the
//! current refresh has none yet, and otherwise holds it until the next one.
//!
//! Holding costs one refresh of latency. A steady 60 fps source on a 60 Hz display would then
//! stay one refresh behind forever after a single burst, so a run of consecutive holds is ended
//! by presenting one frame early. If holds return straight away the source phase sits right on
//! the refresh boundary; the run allowed before the next catch-up then grows, trading a little
//! latency for not skipping a frame twice a second.

use std::collections::VecDeque;

const MS: i64 = 1_000_000;
/// The compositor picks frames up shortly after the vertical blank, not exactly on it.
const COMPOSE_GUARD: i64 = 3 * MS / 2;
/// Spacing used when the display timing is unknown.
const FALLBACK_SPACING: i64 = 6 * MS;
/// A frame this old is skipped if a newer one is waiting.
const STALE: i64 = 45 * MS;
/// Holds up to 3 frames so short 2-3 frame Wi-Fi micro-bursts pace smoothly across consecutive
/// refreshes instead of dropping frames and causing visible hitches.
const CAPACITY: usize = 3;
const CATCH_UP_MIN: i64 = 300 * MS;
const CATCH_UP_MAX: i64 = 2_000 * MS;

/// Display timing in the same nanosecond clock as `now`: any past vertical blank, and the period.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Refresh {
    pub vblank: i64,
    pub period: i64,
}

impl Refresh {
    /// Start of the compositor interval that contains `now`.
    fn interval_start(self, now: i64) -> i64 {
        let origin = self.vblank + COMPOSE_GUARD;
        origin + (now - origin).div_euclid(self.period) * self.period
    }
}

#[derive(Debug, PartialEq)]
pub enum Next<T> {
    Present(T),
    /// Nothing is due before this time.
    WaitUntil(i64),
    Idle,
}

pub struct Pacer<T> {
    queue: VecDeque<(i64, T)>,
    /// Present every frame as soon as it is decoded, whatever the display is doing.
    pub immediate: bool,
    last_release: Option<i64>,
    holding_since: Option<i64>,
    last_catch_up: Option<i64>,
    catch_up_after: i64,
    skipped: u64,
}

impl<T> Default for Pacer<T> {
    fn default() -> Self {
        Self {
            queue: VecDeque::with_capacity(CAPACITY + 1),
            immediate: false,
            last_release: None,
            holding_since: None,
            last_catch_up: None,
            catch_up_after: CATCH_UP_MIN,
            skipped: 0,
        }
    }
}

impl<T> Pacer<T> {
    pub fn push(&mut self, now: i64, frame: T) {
        self.queue.push_back((now, frame));
        while self.queue.len() > CAPACITY {
            self.skip_oldest();
        }
    }

    pub fn clear(&mut self) {
        self.queue.clear();
        self.last_release = None;
        self.holding_since = None;
    }

    /// Frames discarded without being presented since the last call.
    pub fn take_skipped(&mut self) -> u64 {
        std::mem::take(&mut self.skipped)
    }

    pub fn poll(&mut self, now: i64, refresh: Option<Refresh>) -> Next<T> {
        while self.queue.len() > 1
            && (self.immediate || self.queue.front().is_some_and(|(at, _)| now - at >= STALE))
        {
            self.skip_oldest();
        }
        let Some((arrived, _)) = self.queue.front() else {
            return Next::Idle;
        };
        let arrived = *arrived;
        if let Some(due) = self.due(now, refresh).filter(|due| *due > now) {
            let since = *self.holding_since.get_or_insert(now);
            if now - since < self.catch_up_after {
                return Next::WaitUntil(due);
            }
            self.catch_up(now);
        } else if self.last_release.is_none_or(|last| {
            // Released without being held: the source and the display are in step again.
            refresh.is_none_or(|r| r.interval_start(arrived) > last)
        }) {
            self.holding_since = None;
        }
        self.last_release = Some(now);
        Next::Present(self.queue.pop_front().unwrap().1)
    }

    fn due(&self, now: i64, refresh: Option<Refresh>) -> Option<i64> {
        let last = self.last_release.filter(|_| !self.immediate)?;
        match refresh.filter(|r| r.period > 0) {
            Some(r) => {
                let start = r.interval_start(now);
                (last >= start).then_some(start + r.period)
            }
            None => Some(last + FALLBACK_SPACING),
        }
    }

    fn catch_up(&mut self, now: i64) {
        let soon = self.last_catch_up.is_some_and(|at| now - at < self.catch_up_after * 3);
        self.catch_up_after = if soon {
            (self.catch_up_after * 2).min(CATCH_UP_MAX)
        } else {
            CATCH_UP_MIN
        };
        self.last_catch_up = Some(now);
        self.holding_since = None;
        // The frame presented earlier in this refresh is replaced before it is ever shown.
        self.skipped += 1;
    }

    fn skip_oldest(&mut self) {
        self.queue.pop_front();
        self.skipped += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ60: Refresh = Refresh { vblank: 0, period: 16_666_667 };

    /// Deterministic noise in `-1.0..1.0`.
    struct Noise(u64);
    impl Noise {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
        }
    }

    #[derive(Debug, Default)]
    struct Shown {
        /// Refreshes that repeated the previous picture.
        repeats: usize,
        /// Frames that never reached the screen.
        lost: usize,
        /// Mean time from decode to the compositor picking the frame up.
        delay_ms: f64,
    }

    /// Replays frame arrivals through `release` and samples the window once per refresh, the way
    /// the compositor does.
    fn play(
        arrivals: &[i64],
        refresh: Refresh,
        mut release: impl FnMut(i64, Option<usize>) -> (Option<usize>, Option<i64>),
    ) -> Shown {
        let mut presented: Vec<(i64, usize)> = Vec::new();
        let mut wake: Option<i64> = None;
        let mut next = 0;
        while next < arrivals.len() || wake.is_some() {
            let arrival = arrivals.get(next).copied().unwrap_or(i64::MAX);
            let (now, input) = match wake {
                Some(at) if at < arrival => (at, None),
                _ => {
                    next += 1;
                    (arrival, Some(next - 1))
                }
            };
            let (shown, due) = release(now, input);
            presented.extend(shown.map(|f| (now, f)));
            // Thread wake-ups are up to a millisecond late.
            wake = due.map(|d| d.max(now) + MS / 2);
        }
        let mut out = Shown::default();
        let (mut p, mut last, mut shown) = (0, None, 0usize);
        let end = *arrivals.last().unwrap();
        let mut sample = refresh.vblank + MS;
        while sample <= end {
            let mut current = last;
            while p < presented.len() && presented[p].0 <= sample {
                current = Some(presented[p].1);
                p += 1;
            }
            if current == last {
                out.repeats += usize::from(last.is_some());
            } else {
                out.delay_ms += (sample - arrivals[current.unwrap()]) as f64 / MS as f64;
                shown += 1;
            }
            last = current;
            sample += refresh.period;
        }
        out.delay_ms /= shown.max(1) as f64;
        out.lost = arrivals.len().saturating_sub(shown);
        out
    }

    fn with_pacer(arrivals: &[i64], refresh: Refresh, known: bool, immediate: bool) -> Shown {
        let mut pacer = Pacer { immediate, ..Pacer::default() };
        play(arrivals, refresh, |now, input| {
            if let Some(f) = input {
                pacer.push(now, f);
            }
            match pacer.poll(now, known.then_some(refresh)) {
                Next::Present(f) => (Some(f), (!pacer.queue.is_empty()).then_some(now)),
                Next::WaitUntil(t) => (None, Some(t)),
                Next::Idle => (None, None),
            }
        })
    }

    /// 60 fps for one minute, each frame delayed by up to `jitter_ms`, never reordered.
    fn source(phase_ms: f64, jitter_ms: f64, fps: f64, seed: u64) -> Vec<i64> {
        let mut noise = Noise(seed);
        let mut last = 0;
        (0..(fps * 60.0) as i64)
            .map(|i| {
                let late = (noise.next() + 1.0) / 2.0 * jitter_ms;
                let at = ((i as f64 * 1000.0 / fps + phase_ms + late) * MS as f64) as i64;
                last = at.max(last + 1);
                last
            })
            .collect()
    }

    #[test]
    fn a_frame_in_an_empty_refresh_is_never_delayed() {
        let mut p = Pacer::default();
        for i in 0..600i64 {
            let now = i * HZ60.period + 9 * MS;
            p.push(now, i);
            assert_eq!(p.poll(now, Some(HZ60)), Next::Present(i));
        }
        assert_eq!(p.take_skipped(), 0);
    }

    #[test]
    fn a_burst_is_spread_over_two_refreshes() {
        let mut p = Pacer::default();
        p.push(5 * MS, 1);
        p.push(6 * MS, 2);
        assert_eq!(p.poll(6 * MS, Some(HZ60)), Next::Present(1));
        let due = HZ60.period + COMPOSE_GUARD;
        assert_eq!(p.poll(6 * MS, Some(HZ60)), Next::WaitUntil(due));
        assert_eq!(p.poll(due, Some(HZ60)), Next::Present(2));
        assert_eq!(p.poll(due, Some(HZ60)), Next::Idle);
    }

    #[test]
    fn stale_frames_are_skipped_after_a_stall() {
        let mut p = Pacer::default();
        p.push(0, 1);
        p.push(16 * MS, 2);
        assert_eq!(p.poll(STALE, Some(HZ60)), Next::Present(2));
        assert_eq!(p.take_skipped(), 1);
    }

    #[test]
    fn immediate_mode_never_waits_and_keeps_only_the_newest() {
        let mut p = Pacer { immediate: true, ..Pacer::default() };
        p.push(0, 1);
        p.push(0, 2);
        assert_eq!(p.poll(0, Some(HZ60)), Next::Present(2));
        p.push(1, 3);
        assert_eq!(p.poll(1, Some(HZ60)), Next::Present(3));
    }

    #[test]
    fn one_burst_does_not_leave_a_standing_delay() {
        // Steady source, one frame 14 ms late, then steady again.
        let mut arrivals: Vec<i64> = (0..3600).map(|i| i * HZ60.period + 10 * MS).collect();
        arrivals[100] += 14 * MS;
        let shown = with_pacer(&arrivals, HZ60, true, false);
        assert!(shown.delay_ms < 8.5, "{shown:?}");
        assert!(shown.lost <= 2 && shown.repeats <= 2, "{shown:?}");
    }

    #[test]
    fn unknown_display_timing_still_paces_bursts() {
        let mut p = Pacer::default();
        p.push(0, 1);
        p.push(0, 2);
        assert_eq!(p.poll(0, None), Next::Present(1));
        assert_eq!(p.poll(0, None), Next::WaitUntil(FALLBACK_SPACING));
        assert_eq!(p.poll(FALLBACK_SPACING, None), Next::Present(2));
    }

    /// Sweeps source phase and network jitter on a 60 Hz display.
    #[test]
    fn beats_presenting_on_arrival_across_phases_and_jitter() {
        for jitter in [0.0, 4.0, 8.0, 14.0] {
            let (mut paced, mut raw) = (Shown::default(), Shown::default());
            for phase in 0..16 {
                let arrivals = source(phase as f64 + 0.4, jitter, 60.0, 7 + phase);
                let a = with_pacer(&arrivals, HZ60, true, false);
                let b = with_pacer(&arrivals, HZ60, true, true);
                paced.repeats += a.repeats;
                raw.repeats += b.repeats;
                paced.lost += a.lost;
                raw.lost += b.lost;
                paced.delay_ms += a.delay_ms / 16.0;
                raw.delay_ms += b.delay_ms / 16.0;
            }
            println!("jitter {jitter:>4} ms  paced {paced:?}\n                raw   {raw:?}");
            assert!(paced.repeats <= raw.repeats + 16, "jitter {jitter}: {paced:?} vs {raw:?}");
            assert!(paced.delay_ms <= raw.delay_ms + 17.0, "jitter {jitter}: {paced:?} vs {raw:?}");
        }
    }

    /// Phone and display clocks never match exactly; the phase slides through every value.
    #[test]
    fn clock_drift_does_not_cause_repeated_stutter() {
        for fps in [59.94, 60.06] {
            let arrivals = source(3.0, 2.0, fps, 99);
            let paced = with_pacer(&arrivals, HZ60, true, false);
            let raw = with_pacer(&arrivals, HZ60, true, true);
            println!("{fps} fps  paced {paced:?}\n           raw   {raw:?}");
            assert!(paced.repeats <= raw.repeats, "{fps}: {paced:?} vs {raw:?}");
        }
    }

    #[test]
    fn high_refresh_displays_add_almost_no_delay() {
        let hz144 = Refresh { vblank: 0, period: 6_944_444 };
        let arrivals = source(1.0, 6.0, 60.0, 5);
        let paced = with_pacer(&arrivals, hz144, true, false);
        let raw = with_pacer(&arrivals, hz144, true, true);
        println!("144 Hz  paced {paced:?}\n        raw   {raw:?}");
        assert!(paced.delay_ms < raw.delay_ms + 1.0 && paced.lost <= raw.lost);
    }
}
