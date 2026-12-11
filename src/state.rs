use crate::config::AppConfig;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingStatus {
    Idle,
    Countdown(u32),
    Recording,
    Paused,
    Finalizing,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum AppCommand {
    ToggleRecord,
    StopRecord,
    TogglePause,
    TakeScreenshot,
    ToggleOverlay,
    ToggleFpsOverlay,
    OpenOutputFolder,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct RecordedItem {
    pub path: PathBuf,
    pub kind: String,
    pub size_bytes: u64,
    pub created_label: String,
}

pub struct AppState {
    pub config: Mutex<AppConfig>,
    pub status: Mutex<RecordingStatus>,
    pub elapsed_ms: AtomicU64,
    pub bytes_written: AtomicU64,
    pub frames_encoded: AtomicU64,
    pub actual_fps_x100: AtomicU32,
    pub system_audio_peak_bits: AtomicU32,
    pub mic_audio_peak_bits: AtomicU32,
    pub stop_flag: AtomicBool,
    pub paused_flag: AtomicBool,
    pub screenshot_requested: AtomicBool,
    pub last_error: Mutex<Option<String>>,
    pub status_toast: Mutex<Option<(String, Instant)>>,
    pub recent_files: Mutex<Vec<RecordedItem>>,
    pub monitors: Mutex<Vec<MonitorInfo>>,
    pub windows: Mutex<Vec<WindowInfo>>,
    pub selected_window_hwnd: Mutex<Option<isize>>,
    pub speaker_devices: Mutex<Vec<AudioDeviceInfo>>,
    pub mic_devices: Mutex<Vec<AudioDeviceInfo>>,
    pub audio_refresh_requested: AtomicBool,
    pub audio_refreshing: AtomicBool,
    pub audio_config_epoch: AtomicU64,
    pub overlay_hwnd: Mutex<Option<isize>>,
    pub main_hwnd: Mutex<Option<isize>>,
    pub cmd_tx: Mutex<Option<mpsc::Sender<AppCommand>>>,
}

impl AppState {
    pub fn new(config: AppConfig) -> Self {
        Self {
            config: Mutex::new(config),
            status: Mutex::new(RecordingStatus::Idle),
            elapsed_ms: AtomicU64::new(0),
            bytes_written: AtomicU64::new(0),
            frames_encoded: AtomicU64::new(0),
            actual_fps_x100: AtomicU32::new(0),
            system_audio_peak_bits: AtomicU32::new(0.0f32.to_bits()),
            mic_audio_peak_bits: AtomicU32::new(0.0f32.to_bits()),
            stop_flag: AtomicBool::new(false),
            paused_flag: AtomicBool::new(false),
            screenshot_requested: AtomicBool::new(false),
            last_error: Mutex::new(None),
            status_toast: Mutex::new(None),
            recent_files: Mutex::new(Vec::new()),
            monitors: Mutex::new(Vec::new()),
            windows: Mutex::new(Vec::new()),
            selected_window_hwnd: Mutex::new(None),
            speaker_devices: Mutex::new(Vec::new()),
            mic_devices: Mutex::new(Vec::new()),
            audio_refresh_requested: AtomicBool::new(true),
            audio_refreshing: AtomicBool::new(false),
            audio_config_epoch: AtomicU64::new(1),
            overlay_hwnd: Mutex::new(None),
            main_hwnd: Mutex::new(None),
            cmd_tx: Mutex::new(None),
        }
    }

    pub fn send_command(&self, cmd: AppCommand) {
        if let Ok(guard) = self.cmd_tx.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(cmd);
            }
        }
    }

    pub fn status(&self) -> RecordingStatus {
        *self.status.lock().unwrap()
    }

    pub fn set_status(&self, s: RecordingStatus) {
        *self.status.lock().unwrap() = s;
    }

    pub fn set_system_peak(&self, v: f32) {
        self.system_audio_peak_bits
            .store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn system_peak(&self) -> f32 {
        f32::from_bits(self.system_audio_peak_bits.load(Ordering::Relaxed))
    }

    pub fn set_mic_peak(&self, v: f32) {
        self.mic_audio_peak_bits
            .store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn mic_peak(&self) -> f32 {
        f32::from_bits(self.mic_audio_peak_bits.load(Ordering::Relaxed))
    }

    pub fn set_toast(&self, msg: impl Into<String>) {
        *self.status_toast.lock().unwrap() = Some((msg.into(), Instant::now()));
    }

    pub fn set_error(&self, err: impl Into<String>) {
        *self.last_error.lock().unwrap() = Some(err.into());
    }

    pub fn clear_error(&self) {
        *self.last_error.lock().unwrap() = None;
    }

    pub fn request_audio_refresh(&self) {
        self.audio_refreshing.store(true, Ordering::Release);
        self.audio_refresh_requested.store(true, Ordering::Release);
        self.audio_config_epoch.fetch_add(1, Ordering::AcqRel);
    }

    pub fn notify_audio_config_changed(&self) {
        self.audio_config_epoch.fetch_add(1, Ordering::AcqRel);
    }

    pub fn push_recent(&self, item: RecordedItem) {
        let mut list = self.recent_files.lock().unwrap();
        list.insert(0, item);
        if list.len() > 25 {
            list.truncate(25);
        }
    }
}
