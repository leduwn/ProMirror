use std::collections::BTreeMap;
use std::path::PathBuf;

use promirror_media::gpu_processor::ColorGrading;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorPreset {
    Original,
    PubgMobile,
    EyeCare,
}

impl ColorPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::PubgMobile => "PubgMobile",
            Self::EyeCare => "EyeCare",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "pubgmobile" | "pubg" => Self::PubgMobile,
            "eyecare" => Self::EyeCare,
            _ => Self::Original,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub airplay_name: String,
    pub airplay_enabled: bool,
    /// 0 = 720P, 1 = 1080P, 4 = 2K (default)
    pub airplay_resolution: i32,
    pub color_preset: ColorPreset,
    /// 0..=100 (50 = neutral)
    pub light_value: i32,
    /// 0..=100 (50 = neutral)
    pub saturation_value: i32,
    /// 0..=100 (50 = neutral)
    pub contrast_value: i32,
    /// -50..=50
    pub warmth_value: i32,
    /// 0..=100
    pub sharpness_value: i32,
    /// Virtual Camera ON/OFF (default false for max FPS & 0% VCam overhead)
    pub vcam_enabled: bool,
    pub audio_muted: bool,
    pub audio_volume: f32,
    pub audio_device: String,
    pub topmost: bool,
    pub borderless_video: bool,
    pub auto_fullscreen: bool,
    pub fullscreen_stretch: bool,
    /// Show video without the extra copy that window capture in OBS and TikTok relies on.
    pub low_latency_display: bool,
    pub output_dir: PathBuf,
    pub screenshot_png: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        let pc = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
        let docs = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Pictures")
            .join("ProMirror");
        Self {
            airplay_name: format!("ProMirror[{pc}]"),
            airplay_enabled: true,
            airplay_resolution: 4,
            color_preset: ColorPreset::Original,
            light_value: 50,
            saturation_value: 50,
            contrast_value: 50,
            warmth_value: 0,
            sharpness_value: 12,
            vcam_enabled: false,
            audio_muted: false,
            audio_volume: 1.0,
            audio_device: String::new(),
            topmost: false,
            borderless_video: false,
            auto_fullscreen: false,
            fullscreen_stretch: false,
            low_latency_display: false,
            output_dir: docs,
            screenshot_png: true,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("ProMirror")
            .join("ProMirror")
            .join("Config.ini")
    }

    pub fn load() -> Self {
        let mut cfg = Self::default();
        let path = Self::config_path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return cfg;
        };

        let mut section = String::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_ascii_lowercase();
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            if section != "main" {
                continue;
            }
            match key {
                "AirplaySvrName" if !val.is_empty() => cfg.airplay_name = val.to_string(),
                "AirplayEnabled" => cfg.airplay_enabled = parse_bool(val, true),
                "AirplayResolution" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.airplay_resolution = n;
                    }
                }
                "ColorPreset" => cfg.color_preset = ColorPreset::from_str(val),
                "LightValue" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.light_value = n.clamp(0, 100);
                    }
                }
                "SaturationValue" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.saturation_value = n.clamp(0, 100);
                    }
                }
                "ContrastValue" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.contrast_value = n.clamp(0, 100);
                    }
                }
                "WarmthValue" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.warmth_value = n.clamp(-50, 50);
                    }
                }
                "SharpnessValue" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.sharpness_value = n.clamp(0, 100);
                    }
                }
                "VcamEnabled" => cfg.vcam_enabled = parse_bool(val, false),
                "Topmost" => cfg.topmost = parse_bool(val, false),
                "AdapterGarbWindow" => cfg.borderless_video = parse_bool(val, false),
                "AutoFullscreen" => cfg.auto_fullscreen = parse_bool(val, false),
                "FullscreenForceShow" => cfg.fullscreen_stretch = parse_bool(val, false),
                "LowLatencyDisplay" => cfg.low_latency_display = parse_bool(val, false),
                "OutputDir" if !val.is_empty() => cfg.output_dir = PathBuf::from(val),
                "OutputImageFileFormat" => cfg.screenshot_png = !val.eq_ignore_ascii_case("JPG"),
                "AudioMuted" => cfg.audio_muted = parse_bool(val, false),
                "AudioVolume" => {
                    if let Ok(n) = val.parse::<f32>() {
                        cfg.audio_volume = n.clamp(0.0, 2.0);
                    }
                }
                "AudioDevice" => cfg.audio_device = val.to_string(),
                _ => {}
            }
        }
        cfg
    }

    /// Merges our updated keys into `[Main]` in `Config.ini` without losing any existing sections.
    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        let mut sections: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        let mut cur_sec = "Main".to_string();
        for raw in existing.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                cur_sec = line[1..line.len() - 1].trim().to_string();
                sections.entry(cur_sec.clone()).or_default();
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                sections
                    .entry(cur_sec.clone())
                    .or_default()
                    .push((k.trim().to_string(), v.trim().to_string()));
            }
        }

        let main = sections.entry("Main".to_string()).or_default();
        let updates: Vec<(&str, String)> = vec![
            ("AirplaySvrName", self.airplay_name.clone()),
            ("AirplayEnabled", bool_str(self.airplay_enabled)),
            ("AirplayResolution", self.airplay_resolution.to_string()),
            ("ColorPreset", self.color_preset.as_str().to_string()),
            ("LightValue", self.light_value.to_string()),
            ("SaturationValue", self.saturation_value.to_string()),
            ("ContrastValue", self.contrast_value.to_string()),
            ("WarmthValue", self.warmth_value.to_string()),
            ("SharpnessValue", self.sharpness_value.to_string()),
            ("VcamEnabled", bool_str(self.vcam_enabled)),
            ("Topmost", bool_str(self.topmost)),
            ("AdapterGarbWindow", bool_str(self.borderless_video)),
            ("AutoFullscreen", bool_str(self.auto_fullscreen)),
            ("FullscreenForceShow", bool_str(self.fullscreen_stretch)),
            ("LowLatencyDisplay", bool_str(self.low_latency_display)),
            ("OutputDir", self.output_dir.to_string_lossy().to_string()),
            (
                "OutputImageFileFormat",
                if self.screenshot_png { "PNG" } else { "JPG" }.to_string(),
            ),
            ("AudioMuted", bool_str(self.audio_muted)),
            ("AudioVolume", format!("{:.2}", self.audio_volume)),
            ("AudioDevice", self.audio_device.clone()),
        ];

        for (k, v) in updates {
            if let Some(item) = main.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
                item.1 = v;
            } else {
                main.push((k.to_string(), v));
            }
        }

        let mut out = String::new();
        for (sec, kvs) in sections {
            out.push('[');
            out.push_str(&sec);
            out.push_str("]\r\n");
            for (k, v) in kvs {
                out.push_str(&k);
                out.push('=');
                out.push_str(&v);
                out.push_str("\r\n");
            }
            out.push_str("\r\n");
        }
        let _ = std::fs::write(&path, out);
    }

    pub fn apply_preset(&mut self, preset: ColorPreset) {
        self.color_preset = preset;
        match preset {
            ColorPreset::Original => {
                self.light_value = 50;
                self.contrast_value = 50;
                self.saturation_value = 50;
                self.warmth_value = 0;
                self.sharpness_value = 12;
            }
            ColorPreset::PubgMobile => {
                self.light_value = 54;
                self.contrast_value = 58;
                self.saturation_value = 67;
                self.warmth_value = -3;
                self.sharpness_value = 22;
            }
            ColorPreset::EyeCare => {
                self.light_value = 47;
                self.contrast_value = 46;
                self.saturation_value = 42;
                self.warmth_value = 18;
                self.sharpness_value = 10;
            }
        }
    }

    pub fn color_grading(&self) -> ColorGrading {
        let brightness = ((self.light_value - 50).clamp(-50, 50) as f32) / 100.0;
        let contrast = ((100 + (self.contrast_value - 50)).clamp(50, 150) as f32) / 100.0;
        let saturation = ((100 + (self.saturation_value - 50) * 2).clamp(0, 200) as f32) / 100.0;
        let warmth = self.warmth_value.clamp(-50, 50) as f32;
        let sharpness = (self.sharpness_value.clamp(0, 100) as f32) / 100.0;
        ColorGrading {
            brightness,
            contrast,
            saturation,
            warmth,
            sharpness,
        }
    }
}

fn parse_bool(s: &str, default: bool) -> bool {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => true,
        "false" | "0" | "no" => false,
        _ => default,
    }
}

fn bool_str(b: bool) -> String {
    if b { "True" } else { "False" }.to_string()
}
