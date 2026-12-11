use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureMode {
    ScreenRegion,
    WindowCapture,
    AudioOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoFormat {
    Mp4H264,
    Mp4Hevc,
    AnimatedGif,
}

impl VideoFormat {
    pub fn is_mp4(self) -> bool {
        matches!(self, Self::Mp4H264 | Self::Mp4Hevc)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioFormat {
    M4aAac,
    WavPcm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Bmp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionAlignment {
    Even2,
    Width8Height4,
}

impl Default for ResolutionAlignment {
    fn default() -> Self {
        Self::Width8Height4
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilenameTemplate {
    PrefixDateTimeMs,
    PrefixDateTime,
    PrefixNumber,
}

impl Default for FilenameTemplate {
    fn default() -> Self {
        Self::PrefixDateTimeMs
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WatermarkPos {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiLanguage {
    English,
    Thai,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl CaptureRect {
    pub fn aligned(self, align: ResolutionAlignment) -> Self {
        let (w, h) = match align {
            ResolutionAlignment::Even2 => ((self.width.max(160)) & !1, (self.height.max(120)) & !1),
            ResolutionAlignment::Width8Height4 => {
                ((self.width.max(160)) & !7, (self.height.max(120)) & !3)
            }
        };
        Self {
            x: self.x,
            y: self.y,
            width: w,
            height: h,
        }
    }

    pub fn clamped_even(self) -> Self {
        self.aligned(ResolutionAlignment::Even2)
    }

    pub fn primary_fullscreen(align: ResolutionAlignment) -> Self {
        let monitors = crate::capture::gdi::enumerate_monitors();
        if let Some(m) = monitors.into_iter().find(|m| m.width >= 160 && m.height >= 120) {
            return Self {
                x: m.x,
                y: m.y,
                width: m.width,
                height: m.height,
            }
            .aligned(align);
        }
        Self {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }
        .aligned(align)
    }
}

impl Default for CaptureRect {
    fn default() -> Self {
        Self::primary_fullscreen(ResolutionAlignment::Width8Height4)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBinding {
    /// Virtual-key code (Win32 VK_*)
    pub vk: u32,
    /// Bitmask: 1=Alt, 2=Ctrl, 4=Shift
    pub modifiers: u32,
}

impl KeyBinding {
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        if (self.modifiers & 2) != 0 {
            parts.push("Ctrl".to_string());
        }
        if (self.modifiers & 4) != 0 {
            parts.push("Shift".to_string());
        }
        if (self.modifiers & 1) != 0 {
            parts.push("Alt".to_string());
        }
        parts.push(vk_to_name(self.vk));
        parts.join("+")
    }
}

pub fn vk_to_name(vk: u32) -> String {
    match vk {
        0x70..=0x7B => format!("F{}", vk - 0x70 + 1),
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x20 => "Space".to_string(),
        0x2C => "PrtSc".to_string(),
        0x91 => "ScrollLock".to_string(),
        0x13 => "Pause".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x24 => "Home".to_string(),
        0x23 => "End".to_string(),
        _ => format!("VK_{vk:02X}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    pub record_stop: KeyBinding,
    pub record_stop_enabled: bool,
    pub pause_resume: KeyBinding,
    pub pause_resume_enabled: bool,
    pub screenshot: KeyBinding,
    pub screenshot_enabled: bool,
    pub toggle_overlay: KeyBinding,
    pub toggle_overlay_enabled: bool,
    pub toggle_fps: KeyBinding,
    pub toggle_fps_enabled: bool,
    pub open_folder: KeyBinding,
    pub open_folder_enabled: bool,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            // F2
            record_stop: KeyBinding { vk: 0x71, modifiers: 0 },
            record_stop_enabled: true,
            // Shift+F2
            pause_resume: KeyBinding { vk: 0x71, modifiers: 4 },
            pause_resume_enabled: true,
            // F3
            screenshot: KeyBinding { vk: 0x72, modifiers: 0 },
            screenshot_enabled: true,
            // F4
            toggle_overlay: KeyBinding { vk: 0x73, modifiers: 0 },
            toggle_overlay_enabled: true,
            // F6 (OFF by default like oCam)
            toggle_fps: KeyBinding { vk: 0x75, modifiers: 0 },
            toggle_fps_enabled: false,
            // Shift+S
            open_folder: KeyBinding { vk: 0x53, modifiers: 4 },
            open_folder_enabled: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub mode: CaptureMode,
    pub video_format: VideoFormat,
    pub audio_only_format: AudioFormat,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub smart_storage_saver: bool,
    pub record_system_audio: bool,
    pub record_mic_audio: bool,
    pub selected_speaker_id: Option<String>,
    pub selected_mic_id: Option<String>,
    pub system_volume: f32,
    pub mic_volume: f32,
    pub capture_cursor: bool,
    pub cursor_highlight: bool,
    pub cursor_highlight_color: [u8; 4],
    pub cursor_highlight_radius: u32,
    pub click_effects: bool,
    pub left_click_color: [u8; 3],
    pub right_click_color: [u8; 3],
    pub watermark_enabled: bool,
    pub watermark_text: String,
    pub watermark_image_path: Option<String>,
    pub watermark_pos: WatermarkPos,
    pub watermark_opacity: f32,
    pub show_fps_overlay: bool,
    pub exclude_app_from_capture: bool,
    pub always_on_top: bool,
    pub minimize_on_record: bool,
    pub keyframe_interval_secs: u32,
    pub resolution_alignment: ResolutionAlignment,
    pub countdown_secs: u32,
    pub auto_stop_secs: Option<u64>,
    pub image_format: ImageFormat,
    pub screenshot_include_cursor: bool,
    pub jpeg_quality: u8,
    pub gif_fps: u32,
    pub gif_loop_infinite: bool,
    pub output_dir: PathBuf,
    pub filename_prefix: String,
    pub filename_template: FilenameTemplate,
    pub file_start_number: u32,
    pub webcam_overlay_enabled: bool,
    pub webcam_pos: WatermarkPos,
    pub webcam_size_pct: u32,
    pub prefer_hardware_encoder: bool,
    pub hotkeys: HotkeyConfig,
    pub language: UiLanguage,
    pub capture_rect: CaptureRect,
    pub overlay_visible: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            mode: CaptureMode::ScreenRegion,
            video_format: VideoFormat::Mp4H264,
            audio_only_format: AudioFormat::M4aAac,
            fps: 30,
            bitrate_kbps: 8_000,
            smart_storage_saver: true,
            record_system_audio: true,
            record_mic_audio: false,
            selected_speaker_id: None,
            selected_mic_id: None,
            system_volume: 1.0,
            mic_volume: 1.0,
            capture_cursor: true,
            cursor_highlight: false,
            cursor_highlight_color: [255, 235, 59, 115],
            cursor_highlight_radius: 26,
            click_effects: true,
            left_click_color: [255, 64, 64],
            right_click_color: [64, 160, 255],
            watermark_enabled: false,
            watermark_text: "OpalCam".to_string(),
            watermark_image_path: None,
            watermark_pos: WatermarkPos::BottomRight,
            watermark_opacity: 0.7,
            show_fps_overlay: false,
            exclude_app_from_capture: true,
            always_on_top: false,
            minimize_on_record: false,
            keyframe_interval_secs: 4,
            resolution_alignment: ResolutionAlignment::Width8Height4,
            countdown_secs: 0,
            auto_stop_secs: None,
            image_format: ImageFormat::Png,
            screenshot_include_cursor: false,
            jpeg_quality: 92,
            gif_fps: 10,
            gif_loop_infinite: true,
            output_dir: default_output_dir(),
            filename_prefix: "OpalCam".to_string(),
            filename_template: FilenameTemplate::PrefixDateTimeMs,
            file_start_number: 1,
            webcam_overlay_enabled: false,
            webcam_pos: WatermarkPos::BottomRight,
            webcam_size_pct: 22,
            prefer_hardware_encoder: true,
            hotkeys: HotkeyConfig::default(),
            language: UiLanguage::English,
            capture_rect: CaptureRect::default(),
            overlay_visible: true,
        }
    }
}

pub fn default_output_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let p = PathBuf::from(profile).join("Videos").join("OpalCam");
        return p;
    }
    PathBuf::from("recordings")
}

pub fn config_file_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata).join("OpalCam").join("settings.json");
    }
    PathBuf::from("settings.json")
}

impl AppConfig {
    pub fn load() -> Self {
        let path = config_file_path();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&text) {
                cfg.capture_rect = cfg.capture_rect.clamped_even();
                if cfg.filename_prefix.trim().is_empty() {
                    cfg.filename_prefix = "OpalCam".to_string();
                }
                let _ = fs::create_dir_all(&cfg.output_dir);
                return cfg;
            }
        }
        let cfg = Self::default();
        let _ = fs::create_dir_all(&cfg.output_dir);
        cfg.save();
        cfg
    }

    pub fn save(&self) {
        let path = config_file_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }

    pub fn ensure_output_dir(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.output_dir)
    }

    pub fn sanitized_prefix(&self) -> String {
        let prefix = self
            .filename_prefix
            .trim()
            .chars()
            .map(|c| {
                if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                    '_'
                } else {
                    c
                }
            })
            .collect::<String>();
        if prefix.is_empty() {
            "OpalCam".to_string()
        } else {
            prefix
        }
    }

    pub fn preview_filename(&self, ext: &str) -> String {
        let prefix = self.sanitized_prefix();
        let now = chrono::Local::now();
        match self.filename_template {
            FilenameTemplate::PrefixDateTimeMs => {
                let ms = now.timestamp_subsec_millis().min(999);
                format!("{prefix}_{}_{ms:03}.{ext}", now.format("%Y_%m_%d_%H_%M_%S"))
            }
            FilenameTemplate::PrefixDateTime => {
                format!("{prefix}_{}.{ext}", now.format("%Y-%m-%d_%H-%M-%S"))
            }
            FilenameTemplate::PrefixNumber => {
                format!("{prefix}_{:04}.{ext}", self.file_start_number.clamp(1, 9999))
            }
        }
    }

    pub fn next_output_path(&self, ext: &str) -> PathBuf {
        let now = chrono::Local::now();
        let prefix = self.sanitized_prefix();
        match self.filename_template {
            FilenameTemplate::PrefixNumber => {
                let start = self.file_start_number.clamp(1, 9999);
                for n in start..start.saturating_add(10_000) {
                    let candidate = self.output_dir.join(format!("{prefix}_{n:04}.{ext}"));
                    if !candidate.exists() {
                        return candidate;
                    }
                }
                self.output_dir
                    .join(format!("{prefix}_{}_{ext}", now.timestamp_millis()))
            }
            FilenameTemplate::PrefixDateTimeMs | FilenameTemplate::PrefixDateTime => {
                let stem = match self.filename_template {
                    FilenameTemplate::PrefixDateTimeMs => {
                        let ms = now.timestamp_subsec_millis().min(999);
                        format!("{prefix}_{}_{ms:03}", now.format("%Y_%m_%d_%H_%M_%S"))
                    }
                    _ => format!("{prefix}_{}", now.format("%Y-%m-%d_%H-%M-%S")),
                };
                let base = self.output_dir.join(format!("{stem}.{ext}"));
                if !base.exists() {
                    return base;
                }
                for idx in 1..=999 {
                    let candidate = self.output_dir.join(format!("{stem}_{idx}.{ext}"));
                    if !candidate.exists() {
                        return candidate;
                    }
                }
                self.output_dir
                    .join(format!("{prefix}_{}_{ext}", now.timestamp_millis()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_rect_clamped_even_enforces_even_and_minimum() {
        let r = CaptureRect {
            x: 15,
            y: 25,
            width: 801,
            height: 603,
        }
        .clamped_even();
        assert_eq!(r.width % 2, 0);
        assert_eq!(r.height % 2, 0);
        assert_eq!(r.width, 800);
        assert_eq!(r.height, 602);

        let tiny = CaptureRect {
            x: 0,
            y: 0,
            width: 33,
            height: 17,
        }
        .clamped_even();
        assert_eq!(tiny.width, 160);
        assert_eq!(tiny.height, 120);
    }

    #[test]
    fn config_roundtrip_serialization() {
        let cfg = AppConfig::default();
        let json = serde_json::to_string(&cfg).expect("serialize");
        let parsed: AppConfig = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.fps, cfg.fps);
        assert_eq!(parsed.capture_rect, cfg.capture_rect);
        assert_eq!(parsed.hotkeys, cfg.hotkeys);
        assert!(parsed.smart_storage_saver);
    }

    #[test]
    fn v101_config_missing_smart_saver_defaults_true() {
        let json = r#"{
            "video_format": "Mp4H264",
            "fps": 30,
            "bitrate_kbps": 8000
        }"#;
        let parsed: AppConfig = serde_json::from_str(json).expect("deserialize v1.0.1 json");
        assert_eq!(parsed.video_format, VideoFormat::Mp4H264);
        assert!(parsed.smart_storage_saver);
    }

    #[test]
    fn v102_config_and_partial_hotkeys_backward_compatible() {
        let json = r#"{
            "video_format": "Mp4H264",
            "fps": 30,
            "hotkeys": {
                "record_stop": { "vk": 113, "modifiers": 0 }
            }
        }"#;
        let parsed: AppConfig = serde_json::from_str(json).expect("deserialize v1.0.2 partial json");
        assert!(parsed.hotkeys.record_stop_enabled);
        assert!(!parsed.hotkeys.toggle_fps_enabled);
        assert_eq!(parsed.resolution_alignment, ResolutionAlignment::Width8Height4);
        assert_eq!(parsed.filename_template, FilenameTemplate::PrefixDateTimeMs);
        assert_eq!(parsed.keyframe_interval_secs, 4);
    }

    #[test]
    fn capture_rect_width8_height4_alignment() {
        let r = CaptureRect {
            x: 10,
            y: 20,
            width: 1605,
            height: 903,
        }
        .aligned(ResolutionAlignment::Width8Height4);
        assert_eq!(r.width % 8, 0);
        assert_eq!(r.height % 4, 0);
        assert_eq!(r.width, 1600);
        assert_eq!(r.height, 900);
    }

    #[test]
    fn filename_template_preview_formats() {
        let mut cfg = AppConfig::default();
        cfg.filename_prefix = "Record".to_string();
        cfg.filename_template = FilenameTemplate::PrefixNumber;
        cfg.file_start_number = 7;
        assert_eq!(cfg.preview_filename("mp4"), "Record_0007.mp4");

        cfg.filename_template = FilenameTemplate::PrefixDateTimeMs;
        let p = cfg.preview_filename("mp4");
        assert!(p.starts_with("Record_") && p.ends_with(".mp4"));
    }

    #[test]
    fn default_capture_rect_matches_primary_monitor_fullscreen() {
        let expected = CaptureRect::primary_fullscreen(ResolutionAlignment::Width8Height4);
        let cfg = AppConfig::default();
        assert_eq!(cfg.capture_rect, expected);
        assert_eq!(cfg.capture_rect.width % 8, 0);
        assert_eq!(cfg.capture_rect.height % 4, 0);

        let custom_json = r#"{
            "capture_rect": { "x": 120, "y": 80, "width": 800, "height": 600 }
        }"#;
        let loaded: AppConfig = serde_json::from_str(custom_json).expect("deserialize custom rect");
        assert_eq!(
            loaded.capture_rect,
            CaptureRect {
                x: 120,
                y: 80,
                width: 800,
                height: 600,
            }
        );
    }
}
