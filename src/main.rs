#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod capture;
mod config;
mod encoder;
mod overlay;
mod selftest;
mod state;
mod ui;

use crate::audio::AudioRingBuffers;
use crate::capture::gdi::{enumerate_monitors, enumerate_capturable_windows};
use crate::config::{AppConfig, CaptureRect, UiLanguage};
use crate::state::{AppCommand, AppState};
use eframe::egui;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use windows::core::w;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, ERROR_ALREADY_EXISTS, HWND, LPARAM, RECT,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, IsIconic, MessageBoxW, SetForegroundWindow, ShowWindow,
    SystemParametersInfoW, MB_ICONINFORMATION, MB_OK, MB_TOPMOST, SPI_GETWORKAREA,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SW_RESTORE,
};

const APP_ICON_PNG: &[u8] = include_bytes!("../assets/opalcam_256.png");
const WIN_W: f32 = 540.0;
const WIN_H: f32 = 232.0;

fn main() {
    // CRITICAL: Must run before any Win32 window, DXGI, GDI, or eframe call
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--self-test") {
        let report_path = args
            .get(pos + 1)
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("opalcam_selftest.json"));
        let code = selftest::run_self_test(&report_path);
        std::process::exit(code);
    }

    let mut cfg = AppConfig::load();

    // Single-instance guard (prevents opening 2 instances simultaneously)
    let instance_mutex = unsafe { CreateMutexW(None, false, w!("Local\\OpalCam_SingleInstance_Mutex")) };
    if let Ok(handle) = &instance_mutex {
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            focus_existing_opalcam_window();
            let is_th = cfg.language == UiLanguage::Thai;
            let (title, msg) = if is_th {
                (
                    w!("OpalCam กำลังทำงานอยู่"),
                    w!("โปรแกรม OpalCam กำลังทำงานอยู่แล้ว\nสามารถเปิดใช้งานได้เพียง 1 หน้าต่างในเวลาเดียวกัน"),
                )
            } else {
                (
                    w!("OpalCam Already Running"),
                    w!("OpalCam is already running.\nOnly one instance of OpalCam can run at a time."),
                )
            };
            unsafe {
                let _ = MessageBoxW(None, msg, title, MB_OK | MB_ICONINFORMATION | MB_TOPMOST);
                let _ = CloseHandle(*handle);
            }
            std::process::exit(0);
        }
    }

    let monitors = enumerate_monitors();
    if let Some(primary) = monitors.first() {
        let fits_any_monitor = monitors.iter().any(|m| {
            cfg.capture_rect.x >= m.x - 100
                && cfg.capture_rect.y >= m.y - 100
                && cfg.capture_rect.x + cfg.capture_rect.width as i32 <= m.x + m.width as i32 + 100
                && cfg.capture_rect.y + cfg.capture_rect.height as i32 <= m.y + m.height as i32 + 100
                && cfg.capture_rect.width <= m.width
                && cfg.capture_rect.height <= m.height
        });
        if !fits_any_monitor {
            cfg.capture_rect = CaptureRect {
                x: primary.x,
                y: primary.y,
                width: primary.width,
                height: primary.height,
            }
            .aligned(cfg.resolution_alignment);
        }
    }

    let (cmd_tx, cmd_rx) = mpsc::channel::<AppCommand>();
    let state = Arc::new(AppState::new(cfg));
    *state.cmd_tx.lock().unwrap() = Some(cmd_tx);
    *state.monitors.lock().unwrap() = monitors;
    *state.windows.lock().unwrap() = enumerate_capturable_windows(std::process::id());

    let rings = Arc::new(AudioRingBuffers::new());
    let shutdown = Arc::new(AtomicBool::new(false));
    audio::spawn_audio_monitor_threads(state.clone(), rings.clone(), shutdown.clone());
    overlay::spawn_overlay_thread(state.clone());
    encoder::mf_mp4::spawn_hevc_capability_probe();

    let icon_data = load_app_icon();
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([WIN_W, WIN_H])
        .with_min_inner_size([500.0, 220.0]);
    if let Some([px, py]) = compute_bottom_right_position(WIN_W, WIN_H) {
        viewport = viewport.with_position([px, py]);
    }
    if let Some(icon) = icon_data {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let state_ui = state.clone();
    let rings_ui = rings.clone();
    let _ = eframe::run_native(
        &format!("OpalCam v{}", env!("CARGO_PKG_VERSION")),
        native_options,
        Box::new(move |cc| {
            install_system_fonts(&cc.egui_ctx);
            cc.egui_ctx.set_visuals(egui::Visuals::light());
            Ok(Box::new(ui::OpalCamApp::new(state_ui, rings_ui, cmd_rx)))
        }),
    );

    shutdown.store(true, Ordering::SeqCst);
    state.stop_flag.store(true, Ordering::SeqCst);
    if let Ok(handle) = instance_mutex {
        unsafe {
            let _ = CloseHandle(handle);
        }
    }
}

fn focus_existing_opalcam_window() {
    unsafe extern "system" fn enum_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
        let mut buf = [0u16; 128];
        let len = GetWindowTextW(hwnd, &mut buf);
        if len > 0 {
            let title = String::from_utf16_lossy(&buf[..len as usize]);
            if title.starts_with("OpalCam") {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(0));
    }
}

fn compute_bottom_right_position(win_w: f32, win_h: f32) -> Option<[f32; 2]> {
    unsafe {
        let mut work = RECT::default();
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut _ as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_err()
        {
            return None;
        }
        let dpi = GetDpiForSystem();
        let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
        let work_right = work.right as f32 / scale;
        let work_bottom = work.bottom as f32 / scale;
        let work_left = work.left as f32 / scale;
        let work_top = work.top as f32 / scale;

        // Account for Win32 titlebar (~34px) and outer border (~8px) so window rests cleanly above taskbar
        let x = (work_right - win_w - 20.0).max(work_left);
        let y = (work_bottom - win_h - 48.0).max(work_top);
        Some([x, y])
    }
}

pub fn load_app_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(APP_ICON_PNG).ok()?.to_rgba8();
    let (width, height) = (img.width(), img.height());
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

pub(crate) fn install_system_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut loaded_names = Vec::new();

    for (name, path) in [
        ("segoe_ui", r"C:\Windows\Fonts\segoeui.ttf"),
        ("leelawadee_ui", r"C:\Windows\Fonts\leelawui.ttf"),
        ("tahoma", r"C:\Windows\Fonts\tahoma.ttf"),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.to_string(), egui::FontData::from_owned(bytes).into());
            loaded_names.push(name.to_string());
        }
    }

    if !loaded_names.is_empty() {
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            for (idx, name) in loaded_names.into_iter().enumerate() {
                family.insert(idx, name);
            }
        }
        ctx.set_fonts(fonts);
    }
}
