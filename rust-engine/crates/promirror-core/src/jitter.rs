//! How much audio must stay buffered so that late packets are not heard.
//!
//! A fixed reserve is wrong both ways: it wastes latency on a good network and still crackles on
//! a bad one. This measures how late packets really are and asks for just enough.

use crate::latency::DelayTrend;

const PEAK_SECONDS: usize = 20;
/// Silence longer than this is a pause in playback, not a late packet.
const PAUSE_MS: f64 = 150.0;
const MARGIN_MS: f64 = 2.5;
const MAX_JITTER_MS: f64 = 145.0;
/// Hold the startup safety floor for this many seconds while observing real network jitter,
/// then relax smoothly to `steady_floor_ms` so calm Wi-Fi / USB networks stay ultra-low latency.
const WARMUP_MS: f64 = 3_000.0;

pub struct JitterTarget {
    trend: DelayTrend<2>,
    /// Total duration of the audio received so far: the sender's clock as heard through it.
    media_ms: f64,
    packet_ms: f64,
    /// Worst lateness in each of the last seconds.
    peaks: [f64; PEAK_SECONDS],
    second: u64,
    startup_floor_ms: f64,
    steady_floor_ms: f64,
}

impl JitterTarget {
    /// `floor_ms` is the least lateness to allow for, before any has been observed.
    pub fn new(floor_ms: f64) -> Self {
        Self::with_floors(floor_ms, floor_ms)
    }

    /// Uses `startup_floor_ms` during the first 3 seconds before network jitter is measured,
    /// then relaxes to `steady_floor_ms` when the network is calm while still expanding up to
    /// `MAX_JITTER_MS` whenever real jitter occurs.
    pub fn with_floors(startup_floor_ms: f64, steady_floor_ms: f64) -> Self {
        let steady = steady_floor_ms.min(startup_floor_ms).max(1.0);
        Self {
            trend: DelayTrend::new(PAUSE_MS),
            media_ms: 0.0,
            packet_ms: 0.0,
            peaks: [0.0; PEAK_SECONDS],
            second: 0,
            startup_floor_ms: startup_floor_ms.max(steady),
            steady_floor_ms: steady,
        }
    }

    pub fn on_packet(&mut self, now_ms: f64, duration_ms: f64) {
        // Measured against the start of the packet, which does not depend on its length.
        let late = self.trend.record(now_ms, self.media_ms);
        self.media_ms += duration_ms;
        self.packet_ms = duration_ms;
        let second = (now_ms / 1000.0) as u64;
        for s in self.second.max(second.saturating_sub(PEAK_SECONDS as u64)) + 1..=second {
            self.peaks[s as usize % PEAK_SECONDS] = 0.0;
        }
        self.second = second;
        let peak = &mut self.peaks[second as usize % PEAK_SECONDS];
        *peak = peak.max(late);
    }

    /// Duration of the packets being received.
    pub fn packet_ms(&self) -> f64 {
        self.packet_ms
    }

    /// Average buffer level to hold, measured just before the sound card takes `read_ms` of audio.
    pub fn target_ms(&self, read_ms: f64) -> f64 {
        // The second-worst second, so that one isolated hiccup does not add latency for all of
        // the following ones.
        let (mut worst, mut second) = (0.0f64, 0.0f64);
        for p in self.peaks {
            if p > worst {
                second = worst;
                worst = p;
            } else if p > second {
                second = p;
            }
        }
        let floor = if self.media_ms < WARMUP_MS {
            self.startup_floor_ms
        } else {
            self.steady_floor_ms
        };
        let jitter = second.clamp(floor, MAX_JITTER_MS);
        read_ms + self.packet_ms / 2.0 + jitter + MARGIN_MS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resampler::{AdaptiveResampler, StereoRing};

    const PACKET_FRAMES: usize = 480;
    const RATE: u32 = 44_100;

    struct Played {
        underruns: u64,
        mean_ms: f64,
    }

    /// Plays two minutes of AirPlay-sized packets, each late by `lateness(i)` ms, through the
    /// real ring and resampler with a sound card that reads every `read_ms`.
    fn play(read_ms: f64, fixed: Option<f64>, drift: f64, mut lateness: impl FnMut(usize) -> f64) -> Played {
        let packet_ms = PACKET_FRAMES as f64 * 1000.0 / RATE as f64;
        let mut ring = StereoRing::new(16_384);
        let mut resampler = AdaptiveResampler::new(28.0);
        let mut jitter = JitterTarget::new(8.0);
        let pcm = vec![0x20u8; PACKET_FRAMES * 4];
        let mut out = vec![[0.0f32; 2]; (48.0 * read_ms) as usize];
        let (mut next, mut due) = (0usize, 0.0f64);
        let (mut sum, mut n, mut warm) = (0.0, 0u32, 0);
        let reads = (120_000.0 / read_ms) as usize;
        for r in 0..reads {
            let now = r as f64 * read_ms;
            while due <= now {
                jitter.on_packet(due, packet_ms);
                ring.push_i16_bytes(&pcm, 2);
                next += 1;
                due = due.max(next as f64 * packet_ms * drift + lateness(next));
            }
            resampler.set_fill(fixed.unwrap_or(jitter.target_ms(read_ms)), packet_ms);
            resampler.process(&mut ring, RATE, 48_000, 1.0, &mut out);
            if r == reads / 6 {
                warm = ring.underruns;
            }
            if r > reads / 6 {
                sum += ring.len() as f64 * 1000.0 / RATE as f64;
                n += 1;
            }
        }
        Played { underruns: ring.underruns - warm, mean_ms: sum / n as f64 }
    }

    fn noise(seed: u64) -> impl FnMut() -> f64 {
        let mut x = seed;
        move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    #[test]
    fn good_network_gets_lower_latency_and_bad_network_gets_no_crackle() {
        for (name, spread) in [("calm", 4.0), ("typical", 15.0), ("busy", 45.0)] {
            for read_ms in [3.0, 10.0] {
                let mut a = noise(11);
                let adaptive = play(read_ms, None, 1.0001, |_| a() * spread);
                let mut b = noise(11);
                let fixed = play(read_ms, Some(42.0), 1.0001, |_| b() * spread);
                println!(
                    "{name:>8} read {read_ms:>4} ms  adaptive {:>5.1} ms / {} underruns   fixed 42: {:>5.1} ms / {}",
                    adaptive.mean_ms, adaptive.underruns, fixed.mean_ms, fixed.underruns
                );
                assert_eq!(adaptive.underruns, 0, "{name} {read_ms}");
                if spread < 20.0 {
                    assert!(adaptive.mean_ms < fixed.mean_ms - 5.0, "{name} {read_ms}");
                }
            }
        }
    }

    /// The first seconds of many streams, before the network has been measured.
    #[test]
    fn sound_starts_without_dropouts() {
        for (name, frames, rate, floor, spread) in [
            ("usb", 1024usize, 48_000u32, 5.0, 4.0),
            ("wifi", 480, 44_100, 12.0, 15.0),
            ("wifi large packets", 1024, 44_100, 12.0, 15.0),
        ] {
            let packet_ms = frames as f64 * 1000.0 / rate as f64;
            for read_ms in [3.0, 10.0] {
                let mut interrupted = 0;
                for seed in 1..=25u64 {
                    let mut late = noise(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
                    let mut ring = StereoRing::new(16_384);
                    let mut resampler = AdaptiveResampler::new(28.0);
                    let mut jitter = JitterTarget::new(floor);
                    let pcm = vec![0x20u8; frames * 4];
                    let mut out = vec![[0.0f32; 2]; (48.0 * read_ms) as usize];
                    let offset = late() * read_ms;
                    let (mut next, mut due) = (0usize, late() * spread);
                    for r in 0..(6_000.0 / read_ms) as usize {
                        let now = offset + r as f64 * read_ms;
                        while due <= now {
                            jitter.on_packet(due, packet_ms);
                            ring.push_i16_bytes(&pcm, 2);
                            next += 1;
                            due = due.max(next as f64 * packet_ms + late() * spread);
                        }
                        resampler.set_fill(jitter.target_ms(read_ms), jitter.packet_ms());
                        resampler.process(&mut ring, rate, 48_000, 1.0, &mut out);
                    }
                    interrupted += u32::from(ring.underruns > 0);
                }
                println!("{name:>18} read {read_ms:>4} ms: {interrupted}/25 starts interrupted");
                assert_eq!(interrupted, 0, "{name} {read_ms}");
            }
        }
    }

    #[test]
    fn one_hiccup_does_not_raise_the_target() {
        let mut j = JitterTarget::new(8.0);
        for i in 0..1_000 {
            let late = if i == 500 { 90.0 } else { 0.0 };
            j.on_packet(i as f64 * 10.0 + late, 10.0);
        }
        assert!(j.target_ms(10.0) < 30.0, "{}", j.target_ms(10.0));
    }

    #[test]
    fn a_pause_in_playback_is_not_lateness() {
        let mut j = JitterTarget::new(8.0);
        for i in 0..2_000 {
            let paused = (i / 200) as f64 * 700.0;
            j.on_packet(i as f64 * 10.0 + paused, 10.0);
        }
        assert!(j.target_ms(10.0) < 30.0, "{}", j.target_ms(10.0));
    }

    #[test]
    fn periodic_wifi_hiccups_every_12s_are_remembered_without_underruns() {
        // Real Wi-Fi routers & iOS background scans cause 45-55 ms bursts every 10-15 s.
        // With a 20 s window, the second-worst peak remembers them and prevents repeat underruns.
        let mut j = JitterTarget::new(20.0);
        for i in 0..3_000 {
            let late = if i > 0 && i % 1_200 == 0 { 55.0 } else { 0.0 };
            j.on_packet(i as f64 * 10.0 + late, 10.0);
        }
        assert!(
            j.target_ms(10.0) >= 65.0,
            "expected periodic 55ms Wi-Fi bursts to raise target, got {:.1}ms",
            j.target_ms(10.0)
        );
    }

    #[test]
    fn calm_wifi_and_usb_relax_below_startup_floor_after_warmup() {
        let mut wifi = JitterTarget::with_floors(14.0, 8.0);
        for i in 0..100 {
            wifi.on_packet(i as f64 * 10.88 + 2.0, 10.88);
        }
        let warm = wifi.target_ms(2.67);
        for i in 100..500 {
            wifi.on_packet(i as f64 * 10.88 + 2.0, 10.88);
        }
        let steady = wifi.target_ms(2.67);
        assert!(warm >= 24.0, "expected safe startup floor, got {warm:.1}ms");
        assert!(steady < warm - 5.0, "expected calm Wi-Fi to relax ({warm:.1} -> {steady:.1}ms)");
        assert!(steady < 20.0, "expected ultra-low steady Wi-Fi target, got {steady:.1}ms");
    }
}
