//! Stereo `f32` ring buffer and drift-tracking resampler (e.g. iPhone 44.1 kHz to 48 kHz).
//! Neither allocates after construction, so both are safe to use on the audio thread.

pub struct StereoRing {
    buf: Vec<[f32; 2]>,
    mask: usize,
    write_pos: usize,
    read_pos: usize,
    pub overruns: u64,
    pub underruns: u64,
}

impl StereoRing {
    /// `capacity_frames` is rounded up to a power of two.
    pub fn new(capacity_frames: usize) -> Self {
        let cap = capacity_frames.max(256).next_power_of_two();
        Self {
            buf: vec![[0.0, 0.0]; cap],
            mask: cap - 1,
            write_pos: 0,
            read_pos: 0,
            overruns: 0,
            underruns: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.write_pos.wrapping_sub(self.read_pos)
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    pub fn clear(&mut self) {
        self.read_pos = self.write_pos;
    }

    /// Pushes interleaved `i16` PCM bytes (mono or stereo).
    pub fn push_i16_bytes(&mut self, bytes: &[u8], channels: u32) {
        let ch = channels.max(1) as usize;
        let frame_bytes = ch * 2;
        let frames = bytes.len() / frame_bytes;
        if frames == 0 {
            return;
        }
        let scale = 1.0f32 / 32768.0;
        let cap = self.capacity();
        if self.len() + frames > cap {
            // Drop oldest excess frames cleanly so latency never builds up.
            let drop_n = (self.len() + frames) - cap;
            self.read_pos = self.read_pos.wrapping_add(drop_n);
            self.overruns += 1;
        }
        for i in 0..frames {
            let base = i * frame_bytes;
            let l = i16::from_le_bytes([bytes[base], bytes[base + 1]]) as f32 * scale;
            let r = if ch >= 2 {
                i16::from_le_bytes([bytes[base + 2], bytes[base + 3]]) as f32 * scale
            } else {
                l
            };
            let idx = self.write_pos & self.mask;
            self.buf[idx] = [l, r];
            self.write_pos = self.write_pos.wrapping_add(1);
        }
    }

    #[inline]
    pub fn peek(&self, offset: usize) -> Option<[f32; 2]> {
        if offset < self.len() {
            Some(self.buf[self.read_pos.wrapping_add(offset) & self.mask])
        } else {
            None
        }
    }

    #[inline]
    pub fn advance(&mut self, count: usize) {
        let n = count.min(self.len());
        self.read_pos = self.read_pos.wrapping_add(n);
    }

    /// Skips `count` frames, blending what would have played into what plays instead so the
    /// splice has no step in it.
    fn skip_blended(&mut self, count: usize) {
        let count = count.min(self.len());
        let fade = SPLICE_FRAMES.min(count).min(self.len() - count);
        for i in 0..fade {
            let from = self.buf[self.read_pos.wrapping_add(i) & self.mask];
            let to = &mut self.buf[self.read_pos.wrapping_add(count + i) & self.mask];
            let t = (i + 1) as f32 / (fade + 1) as f32;
            *to = [from[0] + (to[0] - from[0]) * t, from[1] + (to[1] - from[1]) * t];
        }
        self.advance(count);
    }
}

/// About 5 ms.
const SPLICE_FRAMES: usize = 224;
/// Volume changes and the first sound after silence are ramped over this long.
const RAMP_MS: f32 = 4.0;
/// Speed correction per ms of buffer error:
/// - Draining excess backlog (`err_ms > 0`): faster imperceptible catch-up (~2.8 s time constant, max +0.6%).
/// - Refilling low buffer (`err_ms < 0`): gentle refill (~5 s time constant, min -0.35%).
const DRIFT_PER_MS_DRAIN: f64 = 0.00035;
const DRIFT_PER_MS_FILL: f64 = 0.0002;
const DRIFT_SMOOTHING_MS: f64 = 350.0;
/// How fast sound that stops abruptly dies away, per sample: gone after about 4 ms.
const TAIL_DECAY: f32 = 0.97;

/// 4-point Catmull-Rom resampler that also absorbs the difference between the phone's and the
/// sound card's clocks (at most ±0.4% speed, inaudible) and keeps the buffer near its target.
pub struct AdaptiveResampler {
    phase: f64,
    prev: [[f32; 2]; 4],
    primed: bool,
    /// True after a mid-stream underrun so playback resumes as soon as ~2 packets arrive (~22 ms)
    /// instead of waiting in silence for the full `start_fill_ms` (100+ ms) to refill.
    recovering: bool,
    /// Average level to keep in the buffer.
    target_fill_ms: f64,
    /// Level to start at. Sound starts when a packet arrives, which is when the buffer is at its
    /// fullest, so this is half a packet above the average.
    start_fill_ms: f64,
    smooth_drift: f64,
    /// Current gain, following the requested one without steps.
    gain: f32,
    last_out: [f32; 2],
    /// What is left of sound that was cut off, dying away under whatever comes next.
    tail: [f32; 2],
}

impl AdaptiveResampler {
    pub fn new(target_fill_ms: f64) -> Self {
        Self {
            phase: 0.0,
            prev: [[0.0; 2]; 4],
            primed: false,
            recovering: false,
            target_fill_ms: target_fill_ms.clamp(5.0, 190.0),
            start_fill_ms: target_fill_ms.clamp(5.0, 190.0),
            smooth_drift: 1.0,
            gain: 0.0,
            last_out: [0.0; 2],
            tail: [0.0; 2],
        }
    }

    /// Forgets the sound so far, for a new source on the same sound card.
    pub fn reset(&mut self) {
        self.cut_off();
        self.recovering = false;
    }

    /// Prepares for a sound card that has played nothing yet.
    pub fn restart_output(&mut self) {
        self.cut_off();
        self.recovering = false;
        self.tail = [0.0; 2];
        self.last_out = [0.0; 2];
    }

    /// `packet_ms` is the duration of the packets that fill the buffer.
    pub fn set_fill(&mut self, target_ms: f64, packet_ms: f64) {
        self.target_fill_ms = target_ms.clamp(5.0, 190.0);
        self.start_fill_ms = self.target_fill_ms + packet_ms / 2.0;
    }

    fn cut_off(&mut self) {
        if self.primed {
            self.primed = false;
            self.tail = self.last_out;
        }
    }

    fn fade_tail(&mut self) -> [f32; 2] {
        self.tail = self.tail.map(|s| if s.abs() < 1e-5 { 0.0 } else { s * TAIL_DECAY });
        self.tail
    }

    /// Generates `out.len()` stereo samples, scaled by `gain` (`0.0` when muted).
    pub fn process(
        &mut self,
        ring: &mut StereoRing,
        in_rate: u32,
        out_rate: u32,
        gain: f32,
        out: &mut [[f32; 2]],
    ) {
        let in_r = in_rate.max(8000) as f64;
        let out_r = out_rate.max(8000) as f64;
        let frames = |ms: f64| (in_r * ms / 1000.0) as usize;

        let needed_in = (out.len() as f64 * in_r / out_r).ceil() as usize + 8;
        let start = frames(self.start_fill_ms).max(needed_in);

        if !self.primed {
            // Cold start waits for `start_fill_ms` so iOS's 90 ms initial burst trims cleanly.
            // Mid-stream underrun recovery resumes as soon as ~18 ms is available so a short
            // Wi-Fi hiccup never creates a 100+ ms silence hole; gentle drift refills afterward.
            let min_resume = if self.recovering {
                start.min(needed_in + frames(18.0))
            } else {
                start
            };
            if ring.len() < min_resume {
                out.fill_with(|| self.fade_tail());
                return;
            }
            if ring.len() > start {
                // iOS sends 85-90 ms at once when audio starts; begin with the newest part of it.
                ring.advance(ring.len() - start);
            }
            self.prev = [[0.0; 2]; 4];
            self.phase = 1.0;
            self.smooth_drift = 1.0;
            self.gain = 0.0;
            self.primed = true;
            self.recovering = false;
        } else if ring.len() > start + frames(self.target_fill_ms.clamp(65.0, 95.0)) {
            // Far more than jitter explains: the backlog of a stall. Waiting for the speed
            // correction to absorb it would leave the sound late for many seconds.
            ring.skip_blended(ring.len() - start);
        }

        let err_ms = ring.len() as f64 * 1000.0 / in_r - self.target_fill_ms;
        let slope = if err_ms > 0.0 { DRIFT_PER_MS_DRAIN } else { DRIFT_PER_MS_FILL };
        let desired_drift = (1.0 + err_ms * slope).clamp(0.9965, 1.006);
        let elapsed_ms = out.len() as f64 * 1000.0 / out_r;
        self.smooth_drift +=
            (desired_drift - self.smooth_drift) * (elapsed_ms / DRIFT_SMOOTHING_MS).min(1.0);
        let step = in_r / out_r * self.smooth_drift;
        let gain_step = 1000.0 / (RAMP_MS * out_r as f32);

        for i in 0..out.len() {
            while self.phase >= 1.0 {
                let Some(next) = ring.peek(0) else {
                    // Ran dry: fade to silence instead of stopping on a step, and mark fast
                    // recovery so audio resumes immediately when the next packets arrive.
                    ring.underruns += 1;
                    self.cut_off();
                    self.recovering = true;
                    out[i..].fill_with(|| self.fade_tail());
                    return;
                };
                ring.advance(1);
                self.prev = [self.prev[1], self.prev[2], self.prev[3], next];
                self.phase -= 1.0;
            }
            self.gain += (gain - self.gain).clamp(-gain_step, gain_step);
            let t = self.phase as f32;
            let p = &self.prev;
            let new = [0, 1].map(|c| hermite4(p[0][c], p[1][c], p[2][c], p[3][c], t) * self.gain);
            let tail = self.fade_tail();
            self.last_out = [0, 1].map(|c| (new[c] + tail[c]).clamp(-1.0, 1.0));
            out[i] = self.last_out;
            self.phase += step;
        }
    }
}

#[inline]
fn hermite4(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + c0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_44100_to_48000_preserves_sine_and_zero_underrun() {
        let mut ring = StereoRing::new(16384);
        let mut resampler = AdaptiveResampler::new(25.0);

        // Push 100ms of 440Hz stereo sine @ 44100 Hz
        let n_in = 4410;
        let mut pcm = Vec::with_capacity(n_in * 4);
        for i in 0..n_in {
            let v = ((2.0 * std::f64::consts::PI * 440.0 * (i as f64) / 44100.0).sin() * 16000.0)
                as i16;
            pcm.extend_from_slice(&v.to_le_bytes());
            pcm.extend_from_slice(&v.to_le_bytes());
        }
        ring.push_i16_bytes(&pcm, 2);

        // Pull 50ms @ 48000 Hz (2400 frames)
        let mut out = vec![[0.0f32; 2]; 2400];
        resampler.process(&mut ring, 44100, 48000, 1.0, &mut out);
        assert_eq!(ring.underruns, 0);
        let peak = out.iter().map(|s| s[0].abs()).fold(0.0f32, f32::max);
        assert!(peak > 0.45 && peak < 0.55, "unexpected peak amplitude: {peak}");
    }

    #[test]
    fn airplay_90ms_startup_burst_trims_to_low_latency_without_underrun() {
        let mut ring = StereoRing::new(16384);
        let mut resampler = AdaptiveResampler::new(28.0);

        // Simulate iOS AirPlay 90ms startup burst @ 44100 Hz (3969 frames)
        let n_in = 3969;
        let mut pcm = Vec::with_capacity(n_in * 4);
        for i in 0..n_in {
            let v = ((2.0 * std::f64::consts::PI * 440.0 * (i as f64) / 44100.0).sin() * 12000.0)
                as i16;
            pcm.extend_from_slice(&v.to_le_bytes());
            pcm.extend_from_slice(&v.to_le_bytes());
        }
        ring.push_i16_bytes(&pcm, 2);

        // Pull 10ms @ 48000 Hz (480 frames)
        let mut out = vec![[0.0f32; 2]; 480];
        resampler.process(&mut ring, 44100, 48000, 1.0, &mut out);
        assert_eq!(ring.underruns, 0);
        let rem_ms = (ring.len() as f64) * 1000.0 / 44100.0;
        assert!(
            (15.0..=25.0).contains(&rem_ms),
            "expected trimmed buffer ~20ms after 10ms pull, got {rem_ms:.1}ms"
        );
    }

    fn sine(frames: usize, from: usize) -> Vec<u8> {
        (from..from + frames)
            .flat_map(|i| {
                let v = ((i as f64 * 2.0 * std::f64::consts::PI * 440.0 / 48_000.0).sin() * 16_000.0) as i16;
                let b = v.to_le_bytes();
                [b[0], b[1], b[0], b[1]]
            })
            .collect()
    }

    /// Largest change between neighbouring samples; a click shows up as a far larger one.
    fn steepest(out: &[[f32; 2]]) -> f32 {
        out.windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn start_trim_mute_and_underrun_are_free_of_clicks() {
        let natural = steepest(
            &(0..480)
                .map(|i| [(i as f32 * 0.0576).sin() * 0.489; 2])
                .collect::<Vec<_>>(),
        );
        let mut ring = StereoRing::new(16_384);
        let mut r = AdaptiveResampler::new(20.0);
        let mut heard = Vec::new();
        let (mut sent, mut out) = (0, vec![[0.0f32; 2]; 480]);
        for block in 0..60 {
            // A 100 ms burst at block 20 forces a trim; the source stops at block 50.
            let n = if block == 20 { 4_800 } else if block < 50 { 480 } else { 0 };
            ring.push_i16_bytes(&sine(n, sent), 2);
            sent += n;
            let gain = if (30..40).contains(&block) { 0.0 } else { 1.0 };
            r.process(&mut ring, 48_000, 48_000, gain, &mut out);
            heard.extend_from_slice(&out);
        }
        assert_eq!(ring.underruns, 1);
        assert!(steepest(&heard) < natural * 2.0, "{} vs {natural}", steepest(&heard));
    }

    #[test]
    fn sound_cut_off_at_any_moment_fades_out() {
        // At 440 Hz and 0.489 amplitude the wave itself moves 0.028 per sample; the fade adds 3%.
        let limit = 0.045;
        for block in [144usize, 480] {
            for extra in (0..block).step_by(block / 48) {
                let mut ring = StereoRing::new(16_384);
                let mut r = AdaptiveResampler::new(20.0);
                let mut out = vec![[0.0f32; 2]; block];
                let mut heard = Vec::new();
                // Runs dry after `extra` frames of some block, then the source comes back.
                ring.push_i16_bytes(&sine(960 + extra, 0), 2);
                for _ in 0..12 {
                    r.process(&mut ring, 48_000, 48_000, 1.0, &mut out);
                    heard.extend_from_slice(&out);
                }
                assert_eq!(ring.underruns, 1);
                ring.push_i16_bytes(&sine(2_400 + extra, 0), 2);
                for _ in 0..2 {
                    r.process(&mut ring, 48_000, 48_000, 1.0, &mut out);
                    heard.extend_from_slice(&out);
                }
                // Another phone takes over while this one is playing.
                ring.clear();
                r.reset();
                for _ in 0..2 {
                    r.process(&mut ring, 48_000, 48_000, 1.0, &mut out);
                    heard.extend_from_slice(&out);
                }
                assert!(steepest(&heard) < limit, "{block}/{extra}: {}", steepest(&heard));
                assert!(out[block - 1][0].abs() < 0.001);
            }
        }
    }

    #[test]
    fn mid_stream_underrun_resumes_fast_without_long_silence() {
        let mut ring = StereoRing::new(32_768);
        let mut r = AdaptiveResampler::new(110.0);
        r.set_fill(110.0, 10.88);
        let mut out = vec![[0.0f32; 2]; 480];

        // Prime normally with 130 ms of sine wave, then drain to trigger an underrun.
        ring.push_i16_bytes(&sine(6_240, 0), 2);
        for _ in 0..14 {
            r.process(&mut ring, 48_000, 48_000, 1.0, &mut out);
        }
        assert!(ring.underruns >= 1);

        // Push just 30 ms (~3 Wi-Fi packets) — well below the 115 ms cold-start threshold!
        // Audio MUST resume immediately instead of sitting silent waiting for 115 ms.
        ring.push_i16_bytes(&sine(1_440, 0), 2);
        r.process(&mut ring, 48_000, 48_000, 1.0, &mut out);
        let peak = out.iter().map(|s| s[0].abs()).fold(0.0f32, f32::max);
        assert!(peak > 0.2, "expected immediate audio recovery after underrun, got peak={peak}");
    }
}
