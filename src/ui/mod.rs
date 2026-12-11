pub mod options_dialog;

use crate::audio::AudioRingBuffers;
use crate::capture::gdi::{enumerate_monitors, enumerate_capturable_windows};
use crate::config::{
    AppConfig, AudioFormat, CaptureMode, CaptureRect, UiLanguage, VideoFormat,
};
use crate::encoder;
use crate::encoder::screenshot::capture_and_save_screenshot;
use crate::overlay;
use crate::state::{AppCommand, AppState, RecordedItem, RecordingStatus};
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use options_dialog::{InfoDialogKind, OptionsCategory, OptionsDialogState};
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, SetWindowDisplayAffinity, SW_SHOWNORMAL, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopTab {
    Screen,
    Window,
    Audio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OcamIconKind {
    Record,
    Stop,
    Pause,
    Resume,
    Capture,
    Resize,
    Open,
    Codecs,
    Sound,
}

pub struct OpalCamApp {
    state: Arc<AppState>,
    rings: Arc<AudioRingBuffers>,
    cmd_rx: mpsc::Receiver<AppCommand>,
    recorder_thread: Option<std::thread::JoinHandle<()>>,
    top_tab: TopTab,
    options_dlg: OptionsDialogState,
    last_disk_check: Instant,
    free_gb_cached: f64,
    last_exclude_applied: Option<bool>,
    last_applied_hwnds: Vec<isize>,
    last_always_on_top: Option<bool>,
    last_title: String,
    config_dirty_at: Option<Instant>,
    window_refreshing: Arc<AtomicBool>,
}

impl OpalCamApp {
    pub fn new(
        state: Arc<AppState>,
        rings: Arc<AudioRingBuffers>,
        cmd_rx: mpsc::Receiver<AppCommand>,
    ) -> Self {
        let mode = state.config.lock().unwrap().mode;
        let top_tab = match mode {
            CaptureMode::ScreenRegion => TopTab::Screen,
            CaptureMode::WindowCapture => TopTab::Window,
            CaptureMode::AudioOnly => TopTab::Audio,
        };
        Self {
            state,
            rings,
            cmd_rx,
            recorder_thread: None,
            top_tab,
            options_dlg: OptionsDialogState::default(),
            last_disk_check: Instant::now() - Duration::from_secs(10),
            free_gb_cached: 0.0,
            last_exclude_applied: None,
            last_applied_hwnds: Vec::new(),
            last_always_on_top: None,
            last_title: String::new(),
            config_dirty_at: None,
            window_refreshing: Arc::new(AtomicBool::new(false)),
        }
    }

    fn mark_config_dirty(&mut self, cfg: &AppConfig) {
        *self.state.config.lock().unwrap() = cfg.clone();
        self.config_dirty_at = Some(Instant::now());
    }

    fn flush_dirty_config(&mut self, force: bool) {
        if let Some(at) = self.config_dirty_at {
            if force || at.elapsed() >= Duration::from_millis(400) {
                let cfg = self.state.config.lock().unwrap().clone();
                cfg.save();
                self.config_dirty_at = None;
            }
        }
    }

    fn spawn_window_refresh(&self) {
        if self
            .window_refreshing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let state = self.state.clone();
        let flag = self.window_refreshing.clone();
        std::thread::Builder::new()
            .name("opalcam-win-enum".into())
            .spawn(move || {
                let wins = enumerate_capturable_windows(std::process::id());
                *state.windows.lock().unwrap() = wins;
                flag.store(false, Ordering::Release);
            })
            .ok();
    }

    fn process_commands(&mut self, ctx: &egui::Context) {
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            match cmd {
                AppCommand::ToggleRecord => self.toggle_recording(ctx),
                AppCommand::StopRecord => self.stop_recording(),
                AppCommand::TogglePause => self.toggle_pause(),
                AppCommand::TakeScreenshot => self.take_screenshot(),
                AppCommand::ToggleOverlay => {
                    let mut cfg = self.state.config.lock().unwrap();
                    cfg.overlay_visible = !cfg.overlay_visible;
                    cfg.save();
                    drop(cfg);
                    overlay::notify_overlay_sync(&self.state);
                }
                AppCommand::ToggleFpsOverlay => {
                    let mut cfg = self.state.config.lock().unwrap();
                    cfg.show_fps_overlay = !cfg.show_fps_overlay;
                    let on = cfg.show_fps_overlay;
                    cfg.save();
                    drop(cfg);
                    self.state.set_toast(if on { "FPS Overlay: ON" } else { "FPS Overlay: OFF" });
                }
                AppCommand::OpenOutputFolder => {
                    let dir = {
                        let cfg = self.state.config.lock().unwrap();
                        let _ = cfg.ensure_output_dir();
                        cfg.output_dir.clone()
                    };
                    open_path_in_shell(&dir);
                }
            }
        }
    }

    fn toggle_recording(&mut self, ctx: &egui::Context) {
        let status = self.state.status();
        if status == RecordingStatus::Idle {
            if let Some(h) = self.recorder_thread.take() {
                let _ = h.join();
            }
            let cfg = self.state.config.lock().unwrap().clone();
            let target_win = if cfg.mode == CaptureMode::WindowCapture {
                let selected_hwnd = *self.state.selected_window_hwnd.lock().unwrap();
                let wins = self.state.windows.lock().unwrap();
                selected_hwnd.and_then(|hwnd| {
                    wins.iter()
                        .find(|w| w.hwnd == hwnd)
                        .map(|w| (w.hwnd, w.width, w.height))
                })
            } else {
                None
            };

            if cfg.mode == CaptureMode::WindowCapture && target_win.is_none() {
                self.state
                    .set_error("Please select a target window before recording.");
                return;
            }

            if cfg.minimize_on_record {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
            self.recorder_thread = Some(encoder::spawn_recording_session(
                self.state.clone(),
                self.rings.clone(),
                cfg,
                target_win,
            ));
        } else if matches!(
            status,
            RecordingStatus::Countdown(_) | RecordingStatus::Recording | RecordingStatus::Paused
        ) {
            self.stop_recording();
        }
    }

    fn stop_recording(&mut self) {
        self.state.stop_flag.store(true, Ordering::SeqCst);
        self.state.paused_flag.store(false, Ordering::SeqCst);
    }

    fn toggle_pause(&mut self) {
        let status = self.state.status();
        if status == RecordingStatus::Recording {
            self.state.paused_flag.store(true, Ordering::SeqCst);
            self.state.set_status(RecordingStatus::Paused);
            overlay::notify_overlay_sync(&self.state);
        } else if status == RecordingStatus::Paused {
            self.state.paused_flag.store(false, Ordering::SeqCst);
            self.state.set_status(RecordingStatus::Recording);
            overlay::notify_overlay_sync(&self.state);
        }
    }

    fn take_screenshot(&mut self) {
        let status = self.state.status();
        if status == RecordingStatus::Recording || status == RecordingStatus::Paused {
            self.state.screenshot_requested.store(true, Ordering::SeqCst);
            return;
        }

        let cfg = self.state.config.lock().unwrap().clone();
        let target_win = if cfg.mode == CaptureMode::WindowCapture {
            let selected_hwnd = *self.state.selected_window_hwnd.lock().unwrap();
            let wins = self.state.windows.lock().unwrap();
            selected_hwnd.and_then(|hwnd| {
                wins.iter()
                    .find(|w| w.hwnd == hwnd)
                    .map(|w| (w.hwnd, w.width, w.height))
            })
        } else {
            None
        };

        match capture_and_save_screenshot(&cfg, target_win) {
            Ok(path) => {
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                self.state.push_recent(RecordedItem {
                    path: path.clone(),
                    kind: "Screenshot".to_string(),
                    size_bytes: size,
                    created_label: chrono::Local::now().format("%H:%M:%S").to_string(),
                });
                self.state.set_toast(format!(
                    "Saved: {}",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("")
                ));
            }
            Err(e) => {
                self.state.set_error(format!("Screenshot failed: {e}"));
            }
        }
    }

    fn sync_window_capture_exclusion(&mut self) {
        let exclude = self.state.config.lock().unwrap().exclude_app_from_capture;
        let overlay_raw = *self.state.overlay_hwnd.lock().unwrap();

        struct CollectCtx {
            overlay: Option<isize>,
            list: Vec<isize>,
        }
        unsafe extern "system" fn collect_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam.0 as *mut CollectCtx);
            let raw = hwnd.0 as isize;
            if Some(raw) != ctx.overlay {
                ctx.list.push(raw);
            }
            BOOL(1)
        }

        let mut ctx = CollectCtx {
            overlay: overlay_raw,
            list: Vec::new(),
        };
        unsafe {
            let tid = GetCurrentThreadId();
            let _ = EnumThreadWindows(tid, Some(collect_proc), LPARAM(&mut ctx as *mut _ as isize));
        }
        ctx.list.sort_unstable();

        if let Some(&first) = ctx.list.first() {
            let mut m = self.state.main_hwnd.lock().unwrap();
            if m.is_none() {
                *m = Some(first);
            }
        }

        if self.last_exclude_applied != Some(exclude) || self.last_applied_hwnds != ctx.list {
            for &raw in &ctx.list {
                let hwnd = HWND(raw as *mut c_void);
                unsafe {
                    let _ = SetWindowDisplayAffinity(
                        hwnd,
                        if exclude {
                            WDA_EXCLUDEFROMCAPTURE
                        } else {
                            WDA_NONE
                        },
                    );
                }
            }
            self.last_exclude_applied = Some(exclude);
            self.last_applied_hwnds = ctx.list;
        }
    }

    fn update_free_disk_cache(&mut self, output_dir: &Path) {
        if self.last_disk_check.elapsed() >= Duration::from_secs(3) {
            self.last_disk_check = Instant::now();
            self.free_gb_cached = query_free_gb(output_dir);
        }
    }
}

impl eframe::App for OpalCamApp {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.flush_dirty_config(true);
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_commands(ctx);
        self.sync_window_capture_exclusion();
        self.flush_dirty_config(false);

        let status = self.state.status();
        let is_idle = status == RecordingStatus::Idle;
        ctx.request_repaint_after(Duration::from_millis(if is_idle { 100 } else { 50 }));
        let is_recording = status == RecordingStatus::Recording;
        let is_paused = status == RecordingStatus::Paused;
        let _is_active = !is_idle;

        let mut cfg = self.state.config.lock().unwrap().clone();
        self.update_free_disk_cache(&cfg.output_dir);
        let th = cfg.language == UiLanguage::Thai;

        // Dynamic oCam-style window title: "OpalCam v1.0.2 (x, y, w, h)"
        let ver = env!("CARGO_PKG_VERSION");
        let title = match cfg.mode {
            CaptureMode::ScreenRegion => format!(
                "OpalCam v{ver} ({}, {}, {}, {})",
                cfg.capture_rect.x,
                cfg.capture_rect.y,
                cfg.capture_rect.width,
                cfg.capture_rect.height
            ),
            CaptureMode::WindowCapture => format!("OpalCam v{ver} (Window)"),
            CaptureMode::AudioOnly => format!("OpalCam v{ver} (Audio)"),
        };
        if title != self.last_title {
            self.last_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }

        if self.last_always_on_top != Some(cfg.always_on_top) {
            self.last_always_on_top = Some(cfg.always_on_top);
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                if cfg.always_on_top {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                },
            ));
        }

        // 1. Classic oCam Silver-Gray Tab Bar (Menu | Screen Recording | Game Recording | Audio Recording)
        egui::TopBottomPanel::top("ocam_tab_strip")
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(220, 222, 226))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(164, 167, 172)))
                    .inner_margin(egui::Margin {
                        left: 8,
                        right: 8,
                        top: 5,
                        bottom: 0,
                    }),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;

                    let menu_id = ui.make_persistent_id("ocam_main_menu_popup");
                    let menu_open = ui.memory(|m| m.is_popup_open(menu_id));
                    let menu_btn = ui.add(
                        egui::Button::new(
                            RichText::new(tr(th, "   Menu   ", "   เมนู   "))
                                .color(Color32::from_rgb(20, 20, 22))
                                .size(13.0),
                        )
                        .fill(if menu_open {
                            Color32::WHITE
                        } else {
                            Color32::from_rgb(236, 237, 240)
                        })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if menu_open {
                                Color32::from_rgb(142, 145, 150)
                            } else {
                                Color32::from_rgb(176, 179, 184)
                            },
                        ))
                        .corner_radius(CornerRadius {
                            nw: 4,
                            ne: 4,
                            sw: 0,
                            se: 0,
                        })
                        .min_size(Vec2::new(72.0, 27.0)),
                    );
                    if menu_btn.clicked() {
                        ui.memory_mut(|m| m.toggle_popup(menu_id));
                    }
                    egui::popup_below_widget(
                        ui,
                        menu_id,
                        &menu_btn,
                        egui::PopupCloseBehavior::CloseOnClick,
                        |ui| {
                            ui.set_min_width(188.0);
                            ui.spacing_mut().item_spacing.y = 1.0;
                            egui::Frame::new()
                                .fill(Color32::from_rgb(240, 240, 240))
                                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(150, 150, 150)))
                                .inner_margin(egui::Margin::symmetric(2, 3))
                                .show(ui, |ui| {
                                    if ocam_menu_item(ui, tr(th, "Options...", "ตั้งค่า (Options)..."), Some(0), true).clicked() {
                                        self.options_dlg.open_with(&cfg, OptionsCategory::Record);
                                        ui.close_menu();
                                    }
                                    ui.separator();
                                    if ocam_menu_item(ui, tr(th, "Open Folder...", "เปิดโฟลเดอร์..."), Some(5), true).clicked() {
                                        let _ = cfg.ensure_output_dir();
                                        open_path_in_shell(&cfg.output_dir);
                                        ui.close_menu();
                                    }
                                    if ocam_menu_item(ui, tr(th, "License (Free)...", "สิทธิ์ใช้งาน (ฟรี)..."), Some(0), true).clicked() {
                                        self.options_dlg.open_info(InfoDialogKind::LicenseFree);
                                        ui.close_menu();
                                    }
                                    ui.separator();
                                    if ocam_menu_item(ui, tr(th, "Help...", "วิธีใช้งาน..."), Some(0), true).clicked() {
                                        self.options_dlg.open_info(InfoDialogKind::Help);
                                        ui.close_menu();
                                    }
                                    if ocam_menu_item(ui, tr(th, "About...", "เกี่ยวกับ..."), Some(0), true).clicked() {
                                        self.options_dlg.open_info(InfoDialogKind::About);
                                        ui.close_menu();
                                    }
                                });
                        },
                    );

                    ui.add_enabled_ui(is_idle, |ui| {
                        let ocam_tab = |ui: &mut egui::Ui, active: bool, text: &str, min_w: f32| {
                            let fill = if active {
                                Color32::from_rgb(248, 249, 250)
                            } else {
                                Color32::from_rgb(225, 227, 230)
                            };
                            let fg = if active {
                                Color32::from_rgb(18, 18, 22)
                            } else {
                                Color32::from_rgb(54, 58, 64)
                            };
                            ui.add(
                                egui::Button::new(RichText::new(text).color(fg).size(12.5))
                                    .fill(fill)
                                    .stroke(Stroke::new(
                                        1.0_f32,
                                        if active {
                                            Color32::from_rgb(168, 171, 176)
                                        } else {
                                            Color32::from_rgb(176, 179, 184)
                                        },
                                    ))
                                    .corner_radius(CornerRadius {
                                        nw: 4,
                                        ne: 4,
                                        sw: 0,
                                        se: 0,
                                    })
                                    .min_size(Vec2::new(min_w, 27.0)),
                            )
                        };

                        if ocam_tab(
                            ui,
                            self.top_tab == TopTab::Screen,
                            tr(th, "Screen Recording", "บันทึกหน้าจอ"),
                            116.0,
                        )
                        .clicked()
                        {
                            self.top_tab = TopTab::Screen;
                            cfg.mode = CaptureMode::ScreenRegion;
                            cfg.save();
                            *self.state.config.lock().unwrap() = cfg.clone();
                            overlay::notify_overlay_sync(&self.state);
                        }
                        if ocam_tab(
                            ui,
                            self.top_tab == TopTab::Window,
                            tr(th, "Window Recording", "บันทึกหน้าต่าง"),
                            118.0,
                        )
                        .clicked()
                        {
                            self.top_tab = TopTab::Window;
                            cfg.mode = CaptureMode::WindowCapture;
                            self.mark_config_dirty(&cfg);
                            self.spawn_window_refresh();
                            overlay::notify_overlay_sync(&self.state);
                        }
                        if ocam_tab(
                            ui,
                            self.top_tab == TopTab::Audio,
                            tr(th, "Audio Recording", "บันทึกเสียง"),
                            110.0,
                        )
                        .clicked()
                        {
                            self.top_tab = TopTab::Audio;
                            cfg.mode = CaptureMode::AudioOnly;
                            cfg.save();
                            *self.state.config.lock().unwrap() = cfg.clone();
                            overlay::notify_overlay_sync(&self.state);
                        }
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(if th { "TH" } else { "EN" })
                                        .color(Color32::WHITE)
                                        .strong()
                                        .size(11.0),
                                )
                                .fill(Color32::from_rgb(76, 80, 88))
                                .min_size(Vec2::new(28.0, 21.0)),
                            )
                            .clicked()
                        {
                            cfg.language = if th {
                                UiLanguage::English
                            } else {
                                UiLanguage::Thai
                            };
                            cfg.save();
                            *self.state.config.lock().unwrap() = cfg.clone();
                        }
                    });
                });
            });

        // 2. Bottom Status Bar (compact, clean)
        egui::TopBottomPanel::bottom("ocam_status_bar")
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(236, 239, 244))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(210, 214, 222)))
                    .inner_margin(egui::Margin::symmetric(10, 5)),
            )
            .show(ctx, |ui| {
                let elapsed_ms = self.state.elapsed_ms.load(Ordering::Relaxed);
                let bytes = self.state.bytes_written.load(Ordering::Relaxed);

                let (time_col, status_badge) = match status {
                    RecordingStatus::Idle => (Color32::from_rgb(45, 50, 58), tr(th, "Ready", "พร้อม")),
                    RecordingStatus::Countdown(_s) => (
                        Color32::from_rgb(210, 110, 0),
                        tr(th, "Countdown...", "นับถอยหลัง..."),
                    ),
                    RecordingStatus::Recording => (
                        Color32::from_rgb(215, 32, 32),
                        tr(th, "REC ●", "กำลังบันทึก ●"),
                    ),
                    RecordingStatus::Paused => (
                        Color32::from_rgb(198, 120, 0),
                        tr(th, "Paused ||", "พัก ||"),
                    ),
                    RecordingStatus::Finalizing => (
                        Color32::from_rgb(0, 120, 210),
                        tr(th, "Saving...", "กำลังบันทึก..."),
                    ),
                };

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format_duration_ms(elapsed_ms))
                            .monospace()
                            .strong()
                            .size(14.0)
                            .color(time_col),
                    );
                    ui.separator();
                    ui.label(RichText::new(status_badge).strong().size(12.0).color(time_col));
                    ui.separator();
                    ui.label(
                        RichText::new(format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0)))
                            .monospace()
                            .size(11.5)
                            .color(Color32::from_rgb(75, 82, 92)),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{:.1} GB free", self.free_gb_cached))
                                .size(11.0)
                                .color(Color32::from_rgb(100, 108, 120)),
                        );

                        let recents = self.state.recent_files.lock().unwrap().clone();
                        if !recents.is_empty() {
                            let rec_btn = ui.small_button(format!(
                                "📁 {} ({})",
                                tr(th, "Recent", "ล่าสุด"),
                                recents.len()
                            ));
                            if rec_btn.clicked() {
                                ui.memory_mut(|m| m.open_popup(rec_btn.id));
                            }
                            egui::popup_below_widget(
                                ui,
                                rec_btn.id,
                                &rec_btn,
                                egui::PopupCloseBehavior::CloseOnClickOutside,
                                |ui| {
                                    ui.set_min_width(300.0);
                                    ui.label(RichText::new(tr(th, "Recent Captures", "ไฟล์ล่าสุด")).strong());
                                    ui.separator();
                                    egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                                        for item in &recents {
                                            ui.horizontal(|ui| {
                                                let fname = item
                                                    .path
                                                    .file_name()
                                                    .and_then(|n| n.to_str())
                                                    .unwrap_or("file");
                                                let size_lbl = if item.size_bytes >= 1_048_576 {
                                                    format!("{:.1} MB", item.size_bytes as f64 / 1_048_576.0)
                                                } else {
                                                    format!("{} KB", (item.size_bytes + 512) / 1024)
                                                };
                                                ui.label(RichText::new(&item.created_label).monospace().size(11.0));
                                                ui.label(
                                                    RichText::new(format!(
                                                        "[{}] {}",
                                                        item.kind,
                                                        truncate_str(fname, 20)
                                                    ))
                                                    .size(11.5),
                                                );
                                                ui.label(RichText::new(size_lbl).weak().size(10.5));
                                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                    if ui.small_button(tr(th, "Open", "เปิด")).clicked() {
                                                        open_path_in_shell(&item.path);
                                                    }
                                                });
                                            });
                                        }
                                    });
                                },
                            );
                        }

                        if let Some((msg, when)) = self.state.status_toast.lock().unwrap().as_ref() {
                            if when.elapsed() < Duration::from_secs(5) {
                                ui.label(
                                    RichText::new(truncate_str(msg, 28))
                                        .size(11.0)
                                        .color(Color32::from_rgb(16, 130, 62)),
                                );
                            }
                        }
                    });
                });
            });

        // 3. Main Light oCam Toolbar + Compact Context Strip
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(248, 249, 250))
                    .inner_margin(egui::Margin::symmetric(12, 10)),
            )
            .show(ctx, |ui| {
                if let Some(err) = self.state.last_error.lock().unwrap().clone() {
                    egui::Frame::new()
                        .fill(Color32::from_rgb(254, 226, 226))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(239, 68, 68)))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(err).color(Color32::from_rgb(153, 27, 27)).size(11.5));
                                if ui.small_button("✕").clicked() {
                                    self.state.clear_error();
                                }
                            });
                        });
                    ui.add_space(4.0);
                }

                // === BIG oCam ICON TOOLBAR ===
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    // 1. Record / Stop
                    let (rec_icon, rec_lbl, rec_tip) = if is_recording || is_paused {
                        (
                            OcamIconKind::Stop,
                            tr(th, "Stop", "หยุด"),
                            format!("Stop ({})", cfg.hotkeys.record_stop.label()),
                        )
                    } else if matches!(status, RecordingStatus::Countdown(_)) {
                        (OcamIconKind::Stop, tr(th, "Cancel", "ยกเลิก"), "Cancel".into())
                    } else {
                        (
                            OcamIconKind::Record,
                            tr(th, "Record", "บันทึก"),
                            format!("Start Recording ({})", cfg.hotkeys.record_stop.label()),
                        )
                    };
                    if ocam_icon_button(ui, rec_icon, rec_lbl, true)
                        .on_hover_text(rec_tip)
                        .clicked()
                    {
                        self.toggle_recording(ctx);
                    }

                    // 1b. Pause / Resume (shown cleanly when recording or paused)
                    if is_recording || is_paused {
                        let (p_icon, p_lbl) = if is_paused {
                            (OcamIconKind::Resume, tr(th, "Resume", "ทำต่อ"))
                        } else {
                            (OcamIconKind::Pause, tr(th, "Pause", "พัก"))
                        };
                        if ocam_icon_button(ui, p_icon, p_lbl, true)
                            .on_hover_text(format!("Pause/Resume ({})", cfg.hotkeys.pause_resume.label()))
                            .clicked()
                        {
                            self.toggle_pause();
                        }
                    }

                    // 2. Capture (Screenshot)
                    if ocam_icon_button(
                        ui,
                        OcamIconKind::Capture,
                        tr(th, "Capture", "จับภาพ"),
                        cfg.mode != CaptureMode::AudioOnly,
                    )
                    .on_hover_text(format!("Capture Screenshot ({})", cfg.hotkeys.screenshot.label()))
                    .clicked()
                    {
                        self.take_screenshot();
                    }

                    // 3. Resize
                    let resize_resp = ocam_icon_button(
                        ui,
                        OcamIconKind::Resize,
                        tr(th, "Resize", "ขนาด"),
                        is_idle && cfg.mode == CaptureMode::ScreenRegion,
                    )
                    .on_hover_text("Select capture area size / full screen");
                    if resize_resp.clicked() && is_idle && cfg.mode == CaptureMode::ScreenRegion {
                        let st = self.state.clone();
                        std::thread::spawn(move || {
                            *st.monitors.lock().unwrap() = enumerate_monitors();
                        });
                        ui.memory_mut(|m| m.open_popup(resize_resp.id));
                    }
                    egui::popup_below_widget(
                        ui,
                        resize_resp.id,
                        &resize_resp,
                        egui::PopupCloseBehavior::CloseOnClick,
                        |ui| {
                            ui.set_min_width(210.0);
                            render_resize_menu(ui, &mut cfg, &self.state, th);
                        },
                    );

                    // 4. Open Folder
                    if ocam_icon_button(ui, OcamIconKind::Open, tr(th, "Open", "เปิด"), true)
                        .on_hover_text(format!("Open Output Folder ({})", cfg.hotkeys.open_folder.label()))
                        .clicked()
                    {
                        let _ = cfg.ensure_output_dir();
                        open_path_in_shell(&cfg.output_dir);
                    }

                    // 5. Codecs / Format
                    let codecs_resp = ocam_icon_button(
                        ui,
                        OcamIconKind::Codecs,
                        tr(th, "Codecs", "รูปแบบ"),
                        is_idle,
                    )
                    .on_hover_text("Output format, FPS, and video quality");
                    if codecs_resp.clicked() && is_idle {
                        ui.memory_mut(|m| m.open_popup(codecs_resp.id));
                    }
                    egui::popup_below_widget(
                        ui,
                        codecs_resp.id,
                        &codecs_resp,
                        egui::PopupCloseBehavior::CloseOnClickOutside,
                        |ui| {
                            ui.set_min_width(310.0);
                            render_codecs_popup(ui, &mut cfg, &self.state, th);
                        },
                    );

                    // 6. Sound (oCam-style Sound quick popup + Sound Settings in Options dialog)
                    let audio_enabled = cfg.record_system_audio || cfg.record_mic_audio;
                    let sound_resp = ocam_icon_button_badged(
                        ui,
                        OcamIconKind::Sound,
                        tr(th, "Sound", "เสียง"),
                        true,
                        Some(audio_enabled),
                    )
                    .on_hover_text(tr(
                        th,
                        "Select Speaker / Microphone & Audio Settings",
                        "เลือกลำโพง / ไมโครโฟน และตั้งค่าเสียง",
                    ));
                    if sound_resp.clicked() {
                        self.state.request_audio_refresh();
                        ui.memory_mut(|m| m.open_popup(sound_resp.id));
                    }
                    egui::popup_below_widget(
                        ui,
                        sound_resp.id,
                        &sound_resp,
                        egui::PopupCloseBehavior::CloseOnClickOutside,
                        |ui| {
                            ui.set_min_width(250.0);
                            if render_sound_popup(ui, &mut cfg, &self.state, &mut self.options_dlg, th) {
                                ui.close_menu();
                            }
                        },
                    );
                });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                // === COMPACT MODE-SPECIFIC STRIP ===
                match self.top_tab {
                    TopTab::Screen => {
                        ui.horizontal(|ui| {
                            ui.add_enabled_ui(is_idle, |ui| {
                                let mut changed = false;
                                ui.label(RichText::new(tr(th, "Area:", "พื้นที่:")).strong().size(12.0));
                                ui.label("X");
                                changed |= ui.add(egui::DragValue::new(&mut cfg.capture_rect.x).speed(2.0)).changed();
                                ui.label("Y");
                                changed |= ui.add(egui::DragValue::new(&mut cfg.capture_rect.y).speed(2.0)).changed();
                                ui.label("W");
                                changed |= ui.add(egui::DragValue::new(&mut cfg.capture_rect.width).range(160..=7680).speed(2.0)).changed();
                                ui.label("H");
                                changed |= ui.add(egui::DragValue::new(&mut cfg.capture_rect.height).range(120..=4320).speed(2.0)).changed();

                                if ui
                                    .checkbox(&mut cfg.overlay_visible, tr(th, "Frame (F4)", "กรอบ (F4)"))
                                    .changed()
                                {
                                    changed = true;
                                }
                                if changed {
                                    cfg.capture_rect = cfg.capture_rect.aligned(cfg.resolution_alignment);
                                    cfg.save();
                                    *self.state.config.lock().unwrap() = cfg.clone();
                                    overlay::notify_overlay_sync(&self.state);
                                }
                            });

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let fmt = match cfg.video_format {
                                    VideoFormat::Mp4H264 => {
                                        if cfg.smart_storage_saver {
                                            format!("MP4 H.264 Eco · {}fps", cfg.fps)
                                        } else {
                                            format!("MP4 H.264 · {}fps", cfg.fps)
                                        }
                                    }
                                    VideoFormat::Mp4Hevc => {
                                        if cfg.smart_storage_saver {
                                            format!("MP4 HEVC Eco · {}fps", cfg.fps)
                                        } else {
                                            format!("MP4 HEVC · {}fps", cfg.fps)
                                        }
                                    }
                                    VideoFormat::AnimatedGif => format!("GIF · {}fps", cfg.fps.min(15)),
                                };
                                ui.label(RichText::new(fmt).size(11.5).color(Color32::from_rgb(70, 80, 95)));
                            });
                        });
                    }
                    TopTab::Window => {
                        ui.add_enabled_ui(is_idle, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(tr(th, "Window:", "หน้าต่าง:")).strong().size(12.0));
                                let wins = self.state.windows.lock().unwrap().clone();
                                let mut sel = *self.state.selected_window_hwnd.lock().unwrap();
                                let sel_label = sel
                                    .and_then(|h| wins.iter().find(|w| w.hwnd == h))
                                    .map(|w| format!("{} ({}x{})", truncate_str(&w.title, 34), w.width, w.height))
                                    .unwrap_or_else(|| tr(th, "-- Select Application Window --", "-- เลือกหน้าต่างโปรแกรม --").to_string());

                                egui::ComboBox::from_id_salt("window_picker")
                                    .selected_text(sel_label)
                                    .width(265.0)
                                    .show_ui(ui, |ui| {
                                        for w in &wins {
                                            let lbl = format!("{} ({}x{})", truncate_str(&w.title, 48), w.width, w.height);
                                            if ui.selectable_value(&mut sel, Some(w.hwnd), lbl).changed() {
                                                *self.state.selected_window_hwnd.lock().unwrap() = sel;
                                            }
                                        }
                                    });
                                if ui.button("↻").on_hover_text("Refresh Windows").clicked() {
                                    self.spawn_window_refresh();
                                }
                                if ui.checkbox(&mut cfg.show_fps_overlay, "FPS").changed() {
                                    self.mark_config_dirty(&cfg);
                                }
                            });
                        });
                    }
                    TopTab::Audio => {
                        ui.horizontal(|ui| {
                            let fmt = match cfg.audio_only_format {
                                AudioFormat::M4aAac => "M4A (AAC 48kHz Stereo)",
                                AudioFormat::WavPcm => "WAV (Lossless PCM 48kHz)",
                            };
                            ui.label(
                                RichText::new(format!(
                                    "{}: {}",
                                    tr(th, "Audio Format", "รูปแบบไฟล์เสียง"),
                                    fmt
                                ))
                                .size(12.0)
                                .color(Color32::from_rgb(70, 80, 95)),
                            );
                        });
                    }
                }

                // === ALWAYS-VISIBLE LIVE AUDIO QUICK BAR ===
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let sys_peak = self.state.system_peak();
                    let mic_peak = self.state.mic_peak();
                    let was_mic = cfg.record_mic_audio;
                    let mut audio_changed = false;

                    audio_changed |= ui
                        .checkbox(&mut cfg.record_system_audio, tr(th, "🔊 System", "🔊 เสียงระบบ"))
                        .changed();
                    draw_vu_meter(
                        ui,
                        if cfg.record_system_audio {
                            vu_meter_level(sys_peak, cfg.system_volume)
                        } else {
                            0.0
                        },
                        72.0,
                    );
                    ui.add_space(6.0);
                    audio_changed |= ui
                        .checkbox(&mut cfg.record_mic_audio, tr(th, "🎤 Mic", "🎤 ไมค์"))
                        .changed();
                    draw_vu_meter(
                        ui,
                        if cfg.record_mic_audio {
                            vu_meter_level(mic_peak, cfg.mic_volume)
                        } else {
                            0.0
                        },
                        72.0,
                    );

                    if audio_changed {
                        self.mark_config_dirty(&cfg);
                        if !was_mic && cfg.record_mic_audio {
                            self.state.request_audio_refresh();
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button(tr(th, "⚙ Sound Options", "⚙ ตั้งค่าเสียง"))
                            .clicked()
                        {
                            self.options_dlg.open_with(&cfg, OptionsCategory::Sound);
                        }
                    });
                });
            });

        // 4. Separate oCam Options / Info Windows
        if let Some(committed) = self.options_dlg.show_viewports(ctx, &self.state) {
            self.top_tab = match committed.mode {
                CaptureMode::ScreenRegion => TopTab::Screen,
                CaptureMode::WindowCapture => TopTab::Window,
                CaptureMode::AudioOnly => TopTab::Audio,
            };
        }
    }
}

fn ocam_icon_button(
    ui: &mut egui::Ui,
    kind: OcamIconKind,
    label: &str,
    enabled: bool,
) -> egui::Response {
    ocam_icon_button_badged(ui, kind, label, enabled, None)
}

fn ocam_icon_button_badged(
    ui: &mut egui::Ui,
    kind: OcamIconKind,
    label: &str,
    enabled: bool,
    audio_badge: Option<bool>,
) -> egui::Response {
    let desired = Vec2::new(78.0, 86.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(desired, sense);

    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        let down = enabled && response.is_pointer_button_down_on();

        let bg = if down {
            Color32::from_rgb(218, 228, 242)
        } else if hovered {
            Color32::from_rgb(233, 241, 252)
        } else {
            Color32::TRANSPARENT
        };
        let border = if hovered || down {
            Stroke::new(1.0_f32, Color32::from_rgb(168, 194, 228))
        } else {
            Stroke::NONE
        };

        let painter = ui.painter();
        painter.rect(rect, CornerRadius::same(6), bg, border, egui::StrokeKind::Inside);

        let icon_center = Pos2::new(rect.center().x, rect.top() + 34.0);
        paint_ocam_icon(painter, kind, icon_center, enabled);

        if let Some(is_on) = audio_badge {
            let badge_c = icon_center + Vec2::new(17.0, 14.0);
            if is_on {
                painter.circle_filled(badge_c, 6.0, Color32::from_rgb(32, 182, 72));
                painter.circle_stroke(badge_c, 6.0, Stroke::new(1.5_f32, Color32::WHITE));
            } else {
                painter.circle_filled(badge_c, 7.5, Color32::from_rgb(220, 42, 42));
                painter.circle_stroke(badge_c, 7.5, Stroke::new(1.2_f32, Color32::WHITE));
                painter.line_segment(
                    [badge_c + Vec2::new(-3.2, -3.2), badge_c + Vec2::new(3.2, 3.2)],
                    Stroke::new(1.8_f32, Color32::WHITE),
                );
                painter.line_segment(
                    [badge_c + Vec2::new(3.2, -3.2), badge_c + Vec2::new(-3.2, 3.2)],
                    Stroke::new(1.8_f32, Color32::WHITE),
                );
            }
        }

        let text_col = if enabled {
            Color32::from_rgb(24, 28, 34)
        } else {
            Color32::from_rgb(155, 160, 168)
        };
        painter.text(
            Pos2::new(rect.center().x, rect.bottom() - 13.0),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            text_col,
        );
    }

    response
}

fn paint_ocam_icon(painter: &egui::Painter, kind: OcamIconKind, c: Pos2, enabled: bool) {
    let dim = |col: Color32| -> Color32 {
        if enabled {
            col
        } else {
            Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 110)
        }
    };

    match kind {
        OcamIconKind::Record => {
            // Glossy 3D red sphere matching oCam Record button
            painter.circle_filled(c + Vec2::new(0.0, 2.0), 23.0, dim(Color32::from_rgba_unmultiplied(0, 0, 0, 35)));
            painter.circle_filled(c, 22.0, dim(Color32::from_rgb(215, 22, 16)));
            painter.circle_filled(c + Vec2::new(-2.0, -3.0), 17.5, dim(Color32::from_rgb(242, 46, 30)));
            painter.circle_filled(c + Vec2::new(-6.0, -8.0), 7.5, dim(Color32::from_rgba_unmultiplied(255, 185, 175, 150)));
            painter.circle_stroke(c, 22.0, Stroke::new(1.5_f32, dim(Color32::from_rgb(150, 16, 12))));
        }
        OcamIconKind::Stop => {
            let r = Rect::from_center_size(c, Vec2::splat(40.0));
            painter.rect_filled(r.translate(Vec2::new(0.0, 2.0)), CornerRadius::same(7), dim(Color32::from_rgba_unmultiplied(0, 0, 0, 35)));
            painter.rect(r, CornerRadius::same(7), dim(Color32::from_rgb(225, 36, 36)), Stroke::new(1.5_f32, dim(Color32::from_rgb(150, 18, 18))), egui::StrokeKind::Outside);
            painter.rect_filled(Rect::from_center_size(c, Vec2::splat(18.0)), CornerRadius::same(2), dim(Color32::WHITE));
        }
        OcamIconKind::Pause => {
            painter.circle_filled(c, 22.0, dim(Color32::from_rgb(235, 145, 20)));
            painter.circle_stroke(c, 22.0, Stroke::new(1.5_f32, dim(Color32::from_rgb(170, 95, 10))));
            painter.rect_filled(Rect::from_center_size(c + Vec2::new(-5.5, 0.0), Vec2::new(6.0, 18.0)), CornerRadius::same(1), dim(Color32::WHITE));
            painter.rect_filled(Rect::from_center_size(c + Vec2::new(5.5, 0.0), Vec2::new(6.0, 18.0)), CornerRadius::same(1), dim(Color32::WHITE));
        }
        OcamIconKind::Resume => {
            painter.circle_filled(c, 22.0, dim(Color32::from_rgb(38, 168, 76)));
            painter.circle_stroke(c, 22.0, Stroke::new(1.5_f32, dim(Color32::from_rgb(22, 115, 48))));
            painter.add(egui::Shape::convex_polygon(
                vec![c + Vec2::new(-6.0, -10.0), c + Vec2::new(11.0, 0.0), c + Vec2::new(-6.0, 10.0)],
                dim(Color32::WHITE),
                Stroke::NONE,
            ));
        }
        OcamIconKind::Capture => {
            // Classic silver & glossy blue desktop monitor
            let stand_neck = Rect::from_center_size(c + Vec2::new(0.0, 15.0), Vec2::new(10.0, 8.0));
            painter.rect_filled(stand_neck, CornerRadius::same(1), dim(Color32::from_rgb(175, 182, 192)));
            let stand_base = Rect::from_center_size(c + Vec2::new(0.0, 20.0), Vec2::new(26.0, 5.0));
            painter.rect(stand_base, CornerRadius::same(2), dim(Color32::from_rgb(198, 204, 214)), Stroke::new(1.0_f32, dim(Color32::from_rgb(125, 132, 142))), egui::StrokeKind::Outside);

            let bezel = Rect::from_center_size(c + Vec2::new(0.0, -2.0), Vec2::new(46.0, 34.0));
            painter.rect(bezel, CornerRadius::same(4), dim(Color32::from_rgb(228, 232, 238)), Stroke::new(1.5_f32, dim(Color32::from_rgb(120, 128, 140))), egui::StrokeKind::Outside);
            let screen = bezel.shrink(4.5);
            painter.rect_filled(screen, CornerRadius::same(2), dim(Color32::from_rgb(24, 96, 206)));
            let gloss = Rect::from_min_max(screen.min, Pos2::new(screen.max.x, screen.center().y));
            painter.rect_filled(gloss, CornerRadius::same(1), dim(Color32::from_rgb(66, 146, 240)));
        }
        OcamIconKind::Resize => {
            // Outer capture frame + blue resize arrows + mini preview box
            let frame = Rect::from_center_size(c + Vec2::new(-2.0, -1.0), Vec2::new(40.0, 32.0));
            painter.rect(frame, CornerRadius::same(2), dim(Color32::from_rgb(218, 228, 242)), Stroke::new(1.5_f32, dim(Color32::from_rgb(130, 140, 154))), egui::StrokeKind::Outside);

            let mini = Rect::from_min_size(c + Vec2::new(2.0, -1.0), Vec2::new(18.0, 15.0));
            painter.rect(mini, CornerRadius::same(2), dim(Color32::from_rgb(44, 94, 168)), Stroke::new(1.5_f32, dim(Color32::from_rgb(24, 30, 40))), egui::StrokeKind::Outside);

            // Top arrow & Left arrow
            let arrow_col = dim(Color32::from_rgb(56, 134, 218));
            let arrow_stroke = Stroke::new(1.0_f32, dim(Color32::from_rgb(20, 45, 80)));
            let ax = c.x + 11.0;
            let ay = c.y - 11.0;
            painter.add(egui::Shape::convex_polygon(
                vec![Pos2::new(ax, ay - 8.0), Pos2::new(ax + 6.0, ay), Pos2::new(ax - 6.0, ay)],
                arrow_col,
                arrow_stroke,
            ));
            painter.rect_filled(Rect::from_center_size(Pos2::new(ax, ay + 4.0), Vec2::new(5.0, 8.0)), CornerRadius::ZERO, arrow_col);

            let lx = c.x - 10.0;
            let ly = c.y + 7.0;
            painter.add(egui::Shape::convex_polygon(
                vec![Pos2::new(lx - 8.0, ly), Pos2::new(lx, ly - 6.0), Pos2::new(lx, ly + 6.0)],
                arrow_col,
                arrow_stroke,
            ));
            painter.rect_filled(Rect::from_center_size(Pos2::new(lx + 4.0, ly), Vec2::new(8.0, 5.0)), CornerRadius::ZERO, arrow_col);
        }
        OcamIconKind::Open => {
            // Golden yellow folder with white paper sheets
            let back = Rect::from_center_size(c + Vec2::new(0.0, -3.0), Vec2::new(42.0, 32.0));
            painter.rect(back, CornerRadius::same(3), dim(Color32::from_rgb(232, 164, 38)), Stroke::new(1.2_f32, dim(Color32::from_rgb(176, 114, 18))), egui::StrokeKind::Outside);
            let tab = Rect::from_min_size(back.min + Vec2::new(2.0, -5.0), Vec2::new(16.0, 6.0));
            painter.rect_filled(tab, CornerRadius::same(2), dim(Color32::from_rgb(232, 164, 38)));

            let paper = Rect::from_center_size(c + Vec2::new(0.0, -6.0), Vec2::new(32.0, 18.0));
            painter.rect(paper, CornerRadius::same(1), dim(Color32::WHITE), Stroke::new(1.0_f32, dim(Color32::from_rgb(190, 195, 202))), egui::StrokeKind::Outside);

            let front = Rect::from_min_max(Pos2::new(back.min.x - 2.0, c.y - 4.0), Pos2::new(back.max.x + 2.0, back.max.y + 2.0));
            painter.rect(front, CornerRadius::same(3), dim(Color32::from_rgb(252, 198, 72)), Stroke::new(1.2_f32, dim(Color32::from_rgb(196, 134, 24))), egui::StrokeKind::Outside);
        }
        OcamIconKind::Codecs => {
            // Filmstrip with golden frames + green '+' badge
            let strip = Rect::from_center_size(c, Vec2::new(34.0, 40.0));
            painter.rect(strip, CornerRadius::same(2), dim(Color32::from_rgb(184, 192, 204)), Stroke::new(1.2_f32, dim(Color32::from_rgb(112, 120, 134))), egui::StrokeKind::Outside);
            for dy in [-10.0, 10.0] {
                let frame = Rect::from_center_size(c + Vec2::new(0.0, dy), Vec2::new(20.0, 14.0));
                painter.rect_filled(frame, CornerRadius::same(1), dim(Color32::from_rgb(245, 192, 48)));
            }
            for sx in [-13.5, 13.5] {
                for sy in [-14.0, -5.0, 5.0, 14.0] {
                    painter.rect_filled(Rect::from_center_size(c + Vec2::new(sx, sy), Vec2::new(3.5, 4.0)), CornerRadius::ZERO, dim(Color32::WHITE));
                }
            }
            let badge_c = c + Vec2::new(12.0, 11.0);
            painter.circle_filled(badge_c, 9.5, dim(Color32::from_rgb(36, 186, 62)));
            painter.circle_stroke(badge_c, 9.5, Stroke::new(1.2_f32, dim(Color32::WHITE)));
            painter.rect_filled(Rect::from_center_size(badge_c, Vec2::new(10.0, 2.8)), CornerRadius::ZERO, dim(Color32::WHITE));
            painter.rect_filled(Rect::from_center_size(badge_c, Vec2::new(2.8, 10.0)), CornerRadius::ZERO, dim(Color32::WHITE));
        }
        OcamIconKind::Sound => {
            // Studio microphone with green cradle & base matching oCam Sound icon
            let capsule = Rect::from_center_size(c + Vec2::new(0.0, -7.0), Vec2::new(16.0, 24.0));
            painter.rect(capsule, CornerRadius::same(8), dim(Color32::from_rgb(232, 236, 242)), Stroke::new(1.5_f32, dim(Color32::from_rgb(122, 130, 140))), egui::StrokeKind::Outside);
            for gy in [-13.0, -8.0, -3.0] {
                painter.line_segment(
                    [c + Vec2::new(-5.0, gy), c + Vec2::new(5.0, gy)],
                    Stroke::new(1.2_f32, dim(Color32::from_rgb(150, 158, 168))),
                );
            }
            let cradle = Rect::from_center_size(c + Vec2::new(0.0, -1.0), Vec2::new(24.0, 20.0));
            painter.rect_stroke(cradle, CornerRadius::same(10), Stroke::new(3.2_f32, dim(Color32::from_rgb(138, 204, 72))), egui::StrokeKind::Outside);
            painter.rect_filled(Rect::from_center_size(c + Vec2::new(0.0, 14.0), Vec2::new(4.0, 9.0)), CornerRadius::ZERO, dim(Color32::from_rgb(138, 204, 72)));
            painter.rect_filled(Rect::from_center_size(c + Vec2::new(0.0, 19.0), Vec2::new(20.0, 4.5)), CornerRadius::same(2), dim(Color32::from_rgb(138, 204, 72)));
        }
    }
}

fn render_codecs_popup(ui: &mut egui::Ui, cfg: &mut AppConfig, state: &Arc<AppState>, th: bool) {
    let mut changed = false;
    ui.label(RichText::new(tr(th, "Codecs & Output Format", "รูปแบบไฟล์และคุณภาพ")).strong());
    ui.separator();

    if cfg.mode == CaptureMode::AudioOnly {
        changed |= ui.radio_value(&mut cfg.audio_only_format, AudioFormat::M4aAac, "M4A (AAC Audio)").changed();
        changed |= ui.radio_value(&mut cfg.audio_only_format, AudioFormat::WavPcm, "WAV (Lossless PCM)").changed();
    } else {
        changed |= ui
            .radio_value(
                &mut cfg.video_format,
                VideoFormat::Mp4H264,
                tr(
                    th,
                    "MP4 (H.264 — Universal Compatibility)",
                    "MP4 (H.264 — มาตรฐาน เปิดได้ทุกโปรแกรม)",
                ),
            )
            .changed();

        let hevc_ok = crate::encoder::mf_mp4::hevc_support_cached().unwrap_or(true);
        ui.add_enabled_ui(hevc_ok, |ui| {
            let hevc_lbl = if hevc_ok {
                tr(
                    th,
                    "MP4 (H.265 / HEVC — Max Space Saver, ~40% smaller)",
                    "MP4 (H.265 / HEVC — ประหยัดพื้นที่สูงสุด เล็กลงอีก ~40%)",
                )
            } else {
                tr(
                    th,
                    "MP4 (H.265 / HEVC — Not supported on this PC)",
                    "MP4 (H.265 / HEVC — เครื่องนี้ไม่รองรับตัวเข้ารหัส HEVC)",
                )
            };
            let mut resp = ui.radio_value(&mut cfg.video_format, VideoFormat::Mp4Hevc, hevc_lbl);
            if !hevc_ok {
                resp = resp.on_disabled_hover_text(tr(
                    th,
                    "Install Microsoft HEVC Video Extensions or GPU HEVC driver to enable.",
                    "ต้องมีตัวเข้ารหัส HEVC ของ Windows หรือการ์ดจอที่รองรับ",
                ));
            }
            changed |= resp.changed();
        });

        changed |= ui
            .radio_value(
                &mut cfg.video_format,
                VideoFormat::AnimatedGif,
                tr(th, "GIF (Animated Image)", "GIF (ภาพเคลื่อนไหว)"),
            )
            .changed();

        if cfg.video_format.is_mp4() {
            ui.add_space(4.0);
            egui::Frame::new()
                .fill(Color32::from_rgb(236, 249, 240))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(154, 214, 172)))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(7, 5))
                .show(ui, |ui| {
                    changed |= ui
                        .checkbox(
                            &mut cfg.smart_storage_saver,
                            RichText::new(tr(
                                th,
                                "⚡ Smart Space Saver (Quality VBR + VFR)",
                                "⚡ ประหยัดพื้นที่อัจฉริยะ (Smart VBR + VFR)",
                            ))
                            .strong()
                            .color(Color32::from_rgb(18, 108, 52)),
                        )
                        .changed();
                    ui.label(
                        RichText::new(tr(
                            th,
                            "Same visual sharpness, 50–85% smaller files automatically",
                            "คมชัดเท่าเดิม 100% แต่ขนาดไฟล์เล็กลง 50–85% อัตโนมัติ",
                        ))
                        .size(11.0)
                        .color(Color32::from_rgb(42, 92, 60)),
                    );
                });
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("FPS:");
            for f in [15u32, 24, 30, 60] {
                changed |= ui.selectable_value(&mut cfg.fps, f, format!("{f}")).changed();
            }
        });
        ui.horizontal(|ui| {
            ui.label(tr(th, "Quality:", "คุณภาพ:"));
            for (kb, name) in [
                (2_500u32, tr(th, "Low", "ประหยัด")),
                (5_000, tr(th, "Med", "สมดุล")),
                (8_000, tr(th, "High", "คมชัดสูง")),
                (18_000, tr(th, "Ultra", "สูงสุด")),
            ] {
                changed |= ui.selectable_value(&mut cfg.bitrate_kbps, kb, name).changed();
            }
        });
    }

    if changed {
        cfg.save();
        *state.config.lock().unwrap() = cfg.clone();
    }
}

fn render_sound_popup(
    ui: &mut egui::Ui,
    cfg: &mut AppConfig,
    state: &Arc<AppState>,
    options_dlg: &mut OptionsDialogState,
    th: bool,
) -> bool {
    let mut should_close = false;
    let mut save_now = false;
    let mut dirty_live = false;
    let mut device_changed = false;
    let mics = state.mic_devices.lock().unwrap().clone();
    let mic_peak = state.mic_peak();

    egui::Frame::new()
        .fill(Color32::from_rgb(240, 240, 240))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(150, 150, 150)))
        .inner_margin(egui::Margin::symmetric(2, 3))
        .show(ui, |ui| {
            let sys_lbl = if cfg.record_system_audio {
                tr(th, "✓ Record system audio", "✓ บันทึกเสียงระบบ (System)")
            } else {
                tr(th, "   Record system audio", "   บันทึกเสียงระบบ (System)")
            };
            if ocam_menu_item(ui, sys_lbl, None, true).clicked() {
                cfg.record_system_audio = !cfg.record_system_audio;
                save_now = true;
            }
            ui.separator();

            let no_mic_lbl = if !cfg.record_mic_audio {
                tr(th, "● Do not record microphone", "● ไม่บันทึกไมโครโฟน")
            } else {
                tr(th, "   Do not record microphone", "   ไม่บันทึกไมโครโฟน")
            };
            if ocam_menu_item(ui, no_mic_lbl, None, true).clicked() {
                cfg.record_mic_audio = false;
                save_now = true;
            }

            let auto_mic_lbl = if cfg.record_mic_audio && cfg.selected_mic_id.is_none() {
                tr(th, "● Auto Active Microphones", "● จับไมค์ทุกตัวอัตโนมัติ")
            } else {
                tr(th, "   Auto Active Microphones", "   จับไมค์ทุกตัวอัตโนมัติ")
            };
            if ocam_menu_item(ui, auto_mic_lbl, None, true).clicked() {
                cfg.record_mic_audio = true;
                cfg.selected_mic_id = None;
                save_now = true;
                device_changed = true;
            }

            let def_mic_lbl =
                if cfg.record_mic_audio && cfg.selected_mic_id.as_deref() == Some("default") {
                    tr(th, "● Windows Default Microphone", "● ไมโครโฟนเริ่มต้นของ Windows")
                } else {
                    tr(th, "   Windows Default Microphone", "   ไมโครโฟนเริ่มต้นของ Windows")
                };
            if ocam_menu_item(ui, def_mic_lbl, None, true).clicked() {
                cfg.record_mic_audio = true;
                cfg.selected_mic_id = Some("default".to_string());
                save_now = true;
                device_changed = true;
            }

            for d in mics.iter().take(4) {
                let is_sel = cfg.record_mic_audio && cfg.selected_mic_id.as_deref() == Some(d.id.as_str());
                let lbl = format!("{} {}", if is_sel { "●" } else { "  " }, truncate_str(&d.name, 34));
                if ocam_menu_item(ui, &lbl, None, true).clicked() {
                    cfg.record_mic_audio = true;
                    cfg.selected_mic_id = Some(d.id.clone());
                    save_now = true;
                    device_changed = true;
                }
            }

            ui.separator();
            ui.horizontal(|ui| {
                ui.add_space(6.0);
                ui.label(RichText::new(tr(th, "🎤 Gain:", "🎤 เกนไมค์:")).size(11.5));
                let resp = ui.add_sized(
                    [92.0, 16.0],
                    egui::Slider::new(&mut cfg.mic_volume, 0.0..=4.0).show_value(false),
                );
                if resp.changed() {
                    dirty_live = true;
                }
                if resp.drag_stopped() {
                    save_now = true;
                }
                ui.label(RichText::new(format!("{:.0}%", cfg.mic_volume * 100.0)).size(11.5));
                draw_vu_meter(
                    ui,
                    if cfg.record_mic_audio {
                        vu_meter_level(mic_peak, cfg.mic_volume)
                    } else {
                        0.0
                    },
                    42.0,
                );
            });

            ui.separator();
            if ocam_menu_item(ui, tr(th, "Sound Settings...", "ตั้งค่าเสียงเพิ่มเติม..."), Some(0), true).clicked() {
                options_dlg.open_with(cfg, OptionsCategory::Sound);
                should_close = true;
            }
        });

    if dirty_live || save_now {
        *state.config.lock().unwrap() = cfg.clone();
    }
    if save_now {
        cfg.save();
    }
    if device_changed {
        state.notify_audio_config_changed();
    }
    should_close
}

fn ocam_menu_item(
    ui: &mut egui::Ui,
    text: &str,
    underline_char_idx: Option<usize>,
    enabled: bool,
) -> egui::Response {
    let desired = Vec2::new(ui.available_width().max(178.0), 24.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(desired, sense);
    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        let (fill, border, fg) = if hovered {
            (
                Color32::from_rgb(232, 118, 62),
                Stroke::new(1.0_f32, Color32::from_rgb(184, 80, 32)),
                Color32::WHITE,
            )
        } else {
            (
                Color32::TRANSPARENT,
                Stroke::NONE,
                if enabled {
                    Color32::from_rgb(20, 20, 22)
                } else {
                    Color32::from_rgb(145, 145, 150)
                },
            )
        };
        let painter = ui.painter();
        painter.rect(rect, CornerRadius::same(2), fill, border, egui::StrokeKind::Inside);

        let font = egui::FontId::proportional(13.0);
        let text_pos = Pos2::new(rect.left() + 18.0, rect.center().y - 7.5);
        if let Some(u_idx) = underline_char_idx {
            let mut job = egui::text::LayoutJob::default();
            for (ci, ch) in text.chars().enumerate() {
                let mut fmt = egui::TextFormat {
                    font_id: font.clone(),
                    color: fg,
                    ..Default::default()
                };
                if ci == u_idx {
                    fmt.underline = Stroke::new(1.0_f32, fg);
                }
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                job.append(s, 0.0, fmt);
            }
            let galley = painter.layout_job(job);
            painter.galley(text_pos, galley, fg);
        } else {
            painter.text(
                Pos2::new(rect.left() + 14.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                text,
                font,
                fg,
            );
        }
    }
    response
}

fn render_resize_menu(ui: &mut egui::Ui, cfg: &mut AppConfig, state: &Arc<AppState>, th: bool) {
    let monitors = {
        let cached = state.monitors.lock().unwrap().clone();
        if cached.is_empty() {
            enumerate_monitors()
        } else {
            cached
        }
    };
    ui.label(RichText::new(tr(th, "Full Screen", "เต็มหน้าจอ")).strong().size(11.5));
    for (idx, m) in monitors.iter().enumerate() {
        let lbl = format!("Display {} ({}x{})", idx + 1, m.width, m.height);
        if ui.button(lbl).clicked() {
            cfg.capture_rect = CaptureRect {
                x: m.x,
                y: m.y,
                width: m.width,
                height: m.height,
            }
            .aligned(cfg.resolution_alignment);
            cfg.overlay_visible = true;
            cfg.save();
            *state.config.lock().unwrap() = cfg.clone();
            overlay::notify_overlay_sync(state);
            ui.close_menu();
        }
    }
    ui.separator();
    ui.label(RichText::new(tr(th, "Presets", "ขนาดมาตรฐาน")).strong().size(11.5));
    for (w, h, tag) in [
        (1920u32, 1080u32, "1920 x 1080 (Full HD)"),
        (1280, 720, "1280 x 720 (HD)"),
        (1024, 768, "1024 x 768 (4:3)"),
        (854, 480, "854 x 480 (SD)"),
        (640, 480, "640 x 480 (VGA)"),
        (720, 1280, "720 x 1280 (Vertical 9:16)"),
    ] {
        if ui.button(tag).clicked() {
            let (mx, my, mw, mh) = monitors
                .first()
                .map(|m| (m.x, m.y, m.width, m.height))
                .unwrap_or((0, 0, 1920, 1080));
            let cw = w.min((mw & !1).max(160));
            let ch = h.min((mh & !1).max(120));
            cfg.capture_rect = CaptureRect {
                x: mx + ((mw as i32 - cw as i32) / 2).max(0),
                y: my + ((mh as i32 - ch as i32) / 2).max(0),
                width: cw,
                height: ch,
            }
            .aligned(cfg.resolution_alignment);
            cfg.overlay_visible = true;
            cfg.save();
            *state.config.lock().unwrap() = cfg.clone();
            overlay::notify_overlay_sync(state);
            ui.close_menu();
        }
    }
}

/// Perceptual dB VU meter mapping (`-48 dBFS .. 0 dBFS` -> `0.0 .. 1.0`) scaled by `volume` gain.
pub(crate) fn vu_meter_level(raw_peak: f32, volume: f32) -> f32 {
    let scaled = raw_peak.max(0.0) * volume.max(0.0);
    if scaled <= 0.004 {
        0.0
    } else {
        ((20.0 * scaled.log10() + 48.0) / 48.0).clamp(0.0, 1.0)
    }
}

pub(crate) fn draw_vu_meter(ui: &mut egui::Ui, level: f32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 12.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(3), Color32::from_rgb(212, 218, 226));
    let filled_w = (rect.width() * level.clamp(0.0, 1.0)).max(0.0);
    if filled_w > 1.0 {
        let mut fill_rect = rect;
        fill_rect.set_width(filled_w);
        let col = if level > 0.88 {
            Color32::from_rgb(225, 50, 50)
        } else if level > 0.68 {
            Color32::from_rgb(235, 170, 20)
        } else {
            Color32::from_rgb(38, 196, 92)
        };
        painter.rect_filled(fill_rect, CornerRadius::same(3), col);
    }
}

fn format_duration_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let tenths = (ms % 1000) / 100;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    format!("{h:02}:{m:02}:{s:02}.{tenths}")
}

pub(crate) fn truncate_str(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub(crate) fn tr<'a>(thai: bool, en: &'a str, th_str: &'a str) -> &'a str {
    if thai { th_str } else { en }
}

fn open_path_in_shell(path: &Path) {
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

fn query_free_gb(path: &Path) -> f64 {
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(Some(0)).collect();
    let mut free_bytes = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_bytes),
            None,
            None,
        )
        .is_ok()
    };
    if ok {
        free_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    } else {
        0.0
    }
}

pub(crate) fn egui_key_to_vk(key: egui::Key) -> Option<u32> {
    use egui::Key::*;
    Some(match key {
        F1 => 0x70,
        F2 => 0x71,
        F3 => 0x72,
        F4 => 0x73,
        F5 => 0x74,
        F6 => 0x75,
        F7 => 0x76,
        F8 => 0x77,
        F9 => 0x78,
        F10 => 0x79,
        F11 => 0x7A,
        F12 => 0x7B,
        A => 0x41,
        B => 0x42,
        C => 0x43,
        D => 0x44,
        E => 0x45,
        F => 0x46,
        G => 0x47,
        H => 0x48,
        I => 0x49,
        J => 0x4A,
        K => 0x4B,
        L => 0x4C,
        M => 0x4D,
        N => 0x4E,
        O => 0x4F,
        P => 0x50,
        Q => 0x51,
        R => 0x52,
        S => 0x53,
        T => 0x54,
        U => 0x55,
        V => 0x56,
        W => 0x57,
        X => 0x58,
        Y => 0x59,
        Z => 0x5A,
        Num0 => 0x30,
        Num1 => 0x31,
        Num2 => 0x32,
        Num3 => 0x33,
        Num4 => 0x34,
        Num5 => 0x35,
        Num6 => 0x36,
        Num7 => 0x37,
        Num8 => 0x38,
        Num9 => 0x39,
        Space => 0x20,
        Home => 0x24,
        End => 0x23,
        Insert => 0x2D,
        Delete => 0x2E,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::vu_meter_level;

    #[test]
    fn vu_meter_level_scales_db_and_volume() {
        assert_eq!(vu_meter_level(0.002, 1.0), 0.0);
        let low_gain = vu_meter_level(0.02, 1.0);
        let high_gain = vu_meter_level(0.02, 3.0);
        assert!(low_gain > 0.2 && high_gain > low_gain);
        assert!((vu_meter_level(1.0, 1.0) - 1.0).abs() < 1e-6);
    }
}
