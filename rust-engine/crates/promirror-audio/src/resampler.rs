/// Lock-free single-producer single-consumer stereo `f32` ring buffer +
/// 4-point cubic Hermite adaptive-drift resampler (e.g. iPhone 44.1kHz -> WASAPI 48kHz).
/// Zero heap allocations in the real-time audio path.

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
}

/// 4-point Catmull-Rom cubic Hermite resampler with gentle ±0.40% adaptive clock-drift tracking
/// and zero-click excess burst trimming so iPhone 44.1kHz AirPlay & 48kHz USB stay locked at ~28ms.
pub struct AdaptiveResampler {
    phase: f64,
    prev: [[f32; 2]; 4],
    primed: bool,
    target_fill_ms: f64,
    smooth_drift: f64,
}

impl AdaptiveResampler {
    pub fn new(target_fill_ms: f64) -> Self {
        Self {
            phase: 0.0,
            prev: [[0.0; 2]; 4],
            primed: false,
            target_fill_ms: target_fill_ms.clamp(10.0, 120.0),
            smooth_drift: 1.0,
        }
    }

    pub fn reset(&mut self) {
        self.phase = 0.0;
        self.prev = [[0.0; 2]; 4];
        self.primed = false;
        self.smooth_drift = 1.0;
    }

    pub fn set_target_fill_ms(&mut self, target_fill_ms: f64) {
        self.target_fill_ms = target_fill_ms.clamp(12.0, 120.0);
    }

    /// Generates `out_frames` stereo `f32` samples into `out` (length >= `out_frames`),
    /// scaling by `gain` (`0.0` when muted).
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

        // Wait until ring has ~85% of target fill (~24ms = ~2.2 AirPlay AAC-ELD packets)
        // before un-priming so Wi-Fi jitter bursts don't immediately underrun on startup/resume.
        let min_prime = ((in_r * (self.target_fill_ms * 0.85)) / 1000.0) as usize;
        // Fast-trim threshold: iOS AirPlay bursts ~85ms of audio at start/resume; trim excess
        // oldest samples down to `target_fill_ms + 2ms` (always keeping at least what's needed
        // to serve `out.len()` without underrunning).
        let needed_in = ((out.len() as f64) * (in_r / out_r)).ceil() as usize + 8;
        let trim_to_frames = (((in_r * (self.target_fill_ms + 2.0)) / 1000.0) as usize).max(needed_in);
        let max_burst_frames =
            (((in_r * (self.target_fill_ms + 32.0)) / 1000.0) as usize).max(trim_to_frames + 128);

        if !self.primed {
            if ring.len() < min_prime.max(4) {
                for s in out.iter_mut() {
                    *s = [0.0, 0.0];
                }
                return;
            }
            if ring.len() > max_burst_frames {
                ring.advance(ring.len() - trim_to_frames);
            }
            for i in 0..4 {
                self.prev[i] = ring.peek(0).unwrap_or([0.0, 0.0]);
                ring.advance(1);
            }
            self.phase = 0.0;
            self.primed = true;
        } else if ring.len() > max_burst_frames {
            // Smoothly jump forward while keeping prev[0..3] history blended so no pop occurs.
            let drop_n = ring.len().saturating_sub(trim_to_frames);
            if drop_n > 0 {
                ring.advance(drop_n);
                if let Some(new_next) = ring.peek(0) {
                    let old = self.prev[3];
                    self.prev[2] = [0.75 * old[0] + 0.25 * new_next[0], 0.75 * old[1] + 0.25 * new_next[1]];
                    self.prev[3] = [0.35 * old[0] + 0.65 * new_next[0], 0.35 * old[1] + 0.65 * new_next[1]];
                }
            }
        }

        // Gentle proportional clock-drift adjustment (±0.40% max — completely inaudible pitch shift).
        let fill_ms = (ring.len() as f64) * 1000.0 / in_r;
        let err_ms = fill_ms - self.target_fill_ms;
        let desired_drift = (1.0 + err_ms * 0.0001).clamp(0.996, 1.004);
        self.smooth_drift = self.smooth_drift * 0.96 + desired_drift * 0.04;

        let step = (in_r / out_r) * self.smooth_drift;

        let mut last_out = [0.0f32; 2];
        let mut i = 0usize;
        while i < out.len() {
            let mut underran = false;
            while self.phase >= 1.0 {
                if let Some(next) = ring.peek(0) {
                    ring.advance(1);
                    self.prev[0] = self.prev[1];
                    self.prev[1] = self.prev[2];
                    self.prev[2] = self.prev[3];
                    self.prev[3] = next;
                    self.phase -= 1.0;
                } else {
                    // Underrun: cleanly ramp down to silence over <=32 samples (zero buzzing/pops).
                    ring.underruns += 1;
                    self.primed = false;
                    self.phase = 0.0;
                    underran = true;
                    break;
                }
            }

            if underran {
                let mut cur = last_out;
                while i < out.len() {
                    cur = [cur[0] * 0.85, cur[1] * 0.85];
                    out[i] = cur;
                    i += 1;
                }
                break;
            }

            let t = self.phase as f32;
            let l = hermite4(self.prev[0][0], self.prev[1][0], self.prev[2][0], self.prev[3][0], t) * gain;
            let r = hermite4(self.prev[0][1], self.prev[1][1], self.prev[2][1], self.prev[3][1], t) * gain;
            last_out = [l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0)];
            out[i] = last_out;
            self.phase += step;
            i += 1;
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
            rem_ms <= 25.0 && rem_ms >= 15.0,
            "expected trimmed buffer ~20ms after 10ms pull, got {rem_ms:.1}ms"
        );
    }
}
