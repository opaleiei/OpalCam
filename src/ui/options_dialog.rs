use crate::capture::gdi::enumerate_monitors;
use crate::config::{
    AppConfig, AudioFormat, CaptureRect, FilenameTemplate, ImageFormat, KeyBinding,
    ResolutionAlignment, UiLanguage, VideoFormat, WatermarkPos,
};
use crate::overlay;
use crate::state::AppState;
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::{w, PCWSTR};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::{draw_vu_meter, egui_key_to_vk, tr, truncate_str};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionsCategory {
    Record,
    Sound,
    Capture,
    AnimatedGif,
    Hotkeys,
    Effect,
    Save,
    TimeLimit,
    Watermark,
    Webcam,
    Performance,
    Language,
}

impl OptionsCategory {
    pub const ALL: [OptionsCategory; 12] = [
        Self::Record,
        Self::Sound,
        Self::Capture,
        Self::AnimatedGif,
        Self::Hotkeys,
        Self::Effect,
        Self::Save,
        Self::TimeLimit,
        Self::Watermark,
        Self::Webcam,
        Self::Performance,
        Self::Language,
    ];

    pub fn label(self, th: bool) -> &'static str {
        match self {
            Self::Record => tr(th, "Record", "การบันทึก"),
            Self::Sound => tr(th, "Sound", "เสียง"),
            Self::Capture => tr(th, "Capture", "จับภาพ"),
            Self::AnimatedGif => tr(th, "Animated GIF", "GIF ภาพเคลื่อนไหว"),
            Self::Hotkeys => tr(th, "Hotkeys", "คีย์ลัด"),
            Self::Effect => tr(th, "Effect", "เอฟเฟกต์"),
            Self::Save => tr(th, "Save", "บันทึกไฟล์"),
            Self::TimeLimit => tr(th, "Timelimit", "จำกัดเวลา"),
            Self::Watermark => tr(th, "Watermark", "ลายน้ำ"),
            Self::Webcam => tr(th, "Webcam", "เว็บแคม"),
            Self::Performance => tr(th, "Performance", "ประสิทธิภาพ"),
            Self::Language => tr(th, "Language", "ภาษา"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordSubTab {
    General,
    Game,
    Resize,
    RecordingArea,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoDialogKind {
    About,
    Help,
    LicenseFree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyTarget {
    RecordStop,
    PauseResume,
    Screenshot,
    ToggleOverlay,
    ToggleFps,
    OpenFolder,
}

pub struct OptionsDialogState {
    pub open: bool,
    pub category: OptionsCategory,
    pub record_subtab: RecordSubTab,
    pub draft: AppConfig,
    pub capturing_hotkey: Option<HotkeyTarget>,
    pub info_dialog: Option<InfoDialogKind>,
    pending_folder_pick: Arc<Mutex<Option<PathBuf>>>,
    folder_picker_open: Arc<AtomicBool>,
    pending_watermark_pick: Arc<Mutex<Option<PathBuf>>>,
    watermark_picker_open: Arc<AtomicBool>,
    orig_audio_sel: (Option<String>, Option<String>),
}

impl Default for OptionsDialogState {
    fn default() -> Self {
        Self {
            open: false,
            category: OptionsCategory::Record,
            record_subtab: RecordSubTab::General,
            draft: AppConfig::default(),
            capturing_hotkey: None,
            info_dialog: None,
            pending_folder_pick: Arc::new(Mutex::new(None)),
            folder_picker_open: Arc::new(AtomicBool::new(false)),
            pending_watermark_pick: Arc::new(Mutex::new(None)),
            watermark_picker_open: Arc::new(AtomicBool::new(false)),
            orig_audio_sel: (None, None),
        }
    }
}

impl OptionsDialogState {
    pub fn open_with(&mut self, current_cfg: &AppConfig, cat: OptionsCategory) {
        self.draft = current_cfg.clone();
        self.orig_audio_sel = (
            current_cfg.selected_speaker_id.clone(),
            current_cfg.selected_mic_id.clone(),
        );
        self.category = cat;
        self.capturing_hotkey = None;
        self.open = true;
    }

    pub fn open_info(&mut self, kind: InfoDialogKind) {
        self.info_dialog = Some(kind);
    }

    /// Renders all panels inside the Options viewport (split out for both live viewport and headless layout tests).
    /// Returns `(clicked_ok, clicked_cancel, clicked_reset)`.
    pub fn render_options_ui(
        &mut self,
        vp_ctx: &egui::Context,
        state: &Arc<AppState>,
    ) -> (bool, bool, bool) {
        let th = self.draft.language == UiLanguage::Thai;
        if self.category == OptionsCategory::Sound {
            vp_ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        let mut clicked_ok = false;
        let mut clicked_cancel = false;
        let mut clicked_reset = false;

        if vp_ctx.input(|i| i.viewport().close_requested()) {
            clicked_cancel = true;
        }

        // Hotkey capture inside Options viewport
        if let Some(target) = self.capturing_hotkey {
            vp_ctx.input(|i| {
                for ev in &i.events {
                    if let egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } = ev
                    {
                        if *key == egui::Key::Escape {
                            self.capturing_hotkey = None;
                            break;
                        }
                        if let Some(vk) = egui_key_to_vk(*key) {
                            let mut mod_mask = 0u32;
                            if modifiers.alt {
                                mod_mask |= 1;
                            }
                            if modifiers.ctrl {
                                mod_mask |= 2;
                            }
                            if modifiers.shift {
                                mod_mask |= 4;
                            }
                            let kb = KeyBinding {
                                vk,
                                modifiers: mod_mask,
                            };
                            match target {
                                HotkeyTarget::RecordStop => self.draft.hotkeys.record_stop = kb,
                                HotkeyTarget::PauseResume => self.draft.hotkeys.pause_resume = kb,
                                HotkeyTarget::Screenshot => self.draft.hotkeys.screenshot = kb,
                                HotkeyTarget::ToggleOverlay => self.draft.hotkeys.toggle_overlay = kb,
                                HotkeyTarget::ToggleFps => self.draft.hotkeys.toggle_fps = kb,
                                HotkeyTarget::OpenFolder => self.draft.hotkeys.open_folder = kb,
                            }
                            self.capturing_hotkey = None;
                            break;
                        }
                    }
                }
            });
        }

        // 1. Bottom bar: Reset... on left, OK / Cancel on right
        egui::TopBottomPanel::bottom("options_bottom_bar")
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(236, 236, 236))
                    .inner_margin(egui::Margin::symmetric(12, 10)),
            )
            .show(vp_ctx, |ui| {
                ui.horizontal(|ui| {
                    if ocam_classic_button(
                        ui,
                        tr(th, "Reset...", "คืนค่าเริ่มต้น..."),
                        Vec2::new(158.0, 28.0),
                    )
                    .clicked()
                    {
                        clicked_reset = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ocam_classic_button(
                            ui,
                            tr(th, "Cancel", "ยกเลิก"),
                            Vec2::new(102.0, 28.0),
                        )
                        .clicked()
                        {
                            clicked_cancel = true;
                        }
                        if ocam_classic_button(
                            ui,
                            tr(th, "OK", "ตกลง"),
                            Vec2::new(102.0, 28.0),
                        )
                        .clicked()
                        {
                            clicked_ok = true;
                        }
                    });
                });
            });

        // 2. Left fixed-width category sidebar (SidePanel ensures CentralPanel gets clean TopDown layout!)
        egui::SidePanel::left("options_left_sidebar")
            .resizable(false)
            .exact_width(156.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(236, 236, 236))
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 6,
                        top: 12,
                        bottom: 4,
                    }),
            )
            .show(vp_ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(172, 172, 172)))
                    .inner_margin(egui::Margin::symmetric(4, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_min_height((ui.available_height() - 2.0).max(200.0));
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 3.0;
                            for cat in OptionsCategory::ALL {
                                if ocam_sidebar_item(ui, cat.label(th), self.category == cat)
                                    .clicked()
                                {
                                    self.category = cat;
                                    self.capturing_hotkey = None;
                                }
                            }
                        });
                    });
            });

        // 3. Right category content panel (always explicit TopDown vertical layout inside bordered white card)
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(236, 236, 236))
                    .inner_margin(egui::Margin {
                        left: 4,
                        right: 12,
                        top: 12,
                        bottom: 4,
                    }),
            )
            .show(vp_ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(172, 172, 172)))
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        let avail = ui.available_size();
                        ui.set_min_size(Vec2::new(avail.x.max(300.0), avail.y.max(200.0)));
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().item_spacing.y = 6.0;
                                    self.render_category_body(ui, state, th);
                                });
                            });
                    });
            });

        (clicked_ok, clicked_cancel, clicked_reset)
    }

    /// Renders any active separate Options or Info viewports.
    /// Returns `Some(committed_cfg)` when user clicks OK in Options.
    pub fn show_viewports(
        &mut self,
        ctx: &egui::Context,
        state: &Arc<AppState>,
    ) -> Option<AppConfig> {
        // Poll non-blocking file/folder pickers spawned off the viewport loop
        if let Some(picked) = self.pending_folder_pick.lock().unwrap().take() {
            self.draft.output_dir = picked;
        }
        if let Some(picked) = self.pending_watermark_pick.lock().unwrap().take() {
            self.draft.watermark_image_path = Some(picked.to_string_lossy().to_string());
        }

        let mut committed: Option<AppConfig> = None;

        if self.open {
            let th = self.draft.language == UiLanguage::Thai;
            let vp_id = egui::ViewportId::from_hash_of("opalcam_options_window");
            let mut builder = egui::ViewportBuilder::default()
                .with_title(tr(th, "Options", "ตั้งค่า (Options)"))
                .with_inner_size([680.0, 535.0])
                .with_resizable(false)
                .with_minimize_button(false)
                .with_maximize_button(false);
            if let Some(icon) = crate::load_app_icon() {
                builder = builder.with_icon(icon);
            }

            let mut clicked_ok = false;
            let mut clicked_cancel = false;
            let mut clicked_reset = false;

            ctx.show_viewport_immediate(vp_id, builder, |vp_ctx, _class| {
                let (ok, cancel, reset) = self.render_options_ui(vp_ctx, state);
                clicked_ok = ok;
                clicked_cancel = cancel;
                clicked_reset = reset;
            });

            if clicked_reset {
                let keep_dir = self.draft.output_dir.clone();
                self.draft = AppConfig {
                    output_dir: keep_dir,
                    ..AppConfig::default()
                };
                self.capturing_hotkey = None;
            } else if clicked_ok {
                self.draft.capture_rect =
                    self.draft.capture_rect.aligned(self.draft.resolution_alignment);
                let _ = self.draft.ensure_output_dir();
                self.draft.save();
                *state.config.lock().unwrap() = self.draft.clone();
                overlay::notify_overlay_sync(state);
                overlay::notify_overlay_rebind_hotkeys(state);
                state.notify_audio_config_changed();
                committed = Some(self.draft.clone());
                self.open = false;
                self.capturing_hotkey = None;
            } else if clicked_cancel {
                {
                    let mut c = state.config.lock().unwrap();
                    c.selected_speaker_id = self.orig_audio_sel.0.clone();
                    c.selected_mic_id = self.orig_audio_sel.1.clone();
                }
                state.notify_audio_config_changed();
                self.open = false;
                self.capturing_hotkey = None;
            }
        }

        if let Some(kind) = self.info_dialog {
            let th = state.config.lock().unwrap().language == UiLanguage::Thai;
            let info_id = egui::ViewportId::from_hash_of("opalcam_info_window");
            let title = match kind {
                InfoDialogKind::About => tr(th, "About OpalCam", "เกี่ยวกับ OpalCam"),
                InfoDialogKind::Help => tr(th, "OpalCam Help", "วิธีใช้งาน OpalCam"),
                InfoDialogKind::LicenseFree => {
                    tr(th, "License (100% Free)", "สิทธิ์การใช้งาน (ฟรี 100%)")
                }
            };
            let mut builder = egui::ViewportBuilder::default()
                .with_title(title)
                .with_inner_size([430.0, 260.0])
                .with_resizable(false)
                .with_minimize_button(false)
                .with_maximize_button(false);
            if let Some(icon) = crate::load_app_icon() {
                builder = builder.with_icon(icon);
            }

            let mut close_info = false;
            ctx.show_viewport_immediate(info_id, builder, |vp_ctx, _class| {
                if vp_ctx.input(|i| i.viewport().close_requested()) {
                    close_info = true;
                }

                egui::TopBottomPanel::bottom("info_bottom_bar")
                    .frame(
                        egui::Frame::new()
                            .fill(Color32::from_rgb(236, 236, 236))
                            .inner_margin(egui::Margin::symmetric(12, 10)),
                    )
                    .show(vp_ctx, |ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ocam_classic_button(
                                ui,
                                tr(th, "OK", "ตกลง"),
                                Vec2::new(96.0, 28.0),
                            )
                            .clicked()
                            {
                                close_info = true;
                            }
                        });
                    });

                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::new()
                            .fill(Color32::WHITE)
                            .inner_margin(egui::Margin::same(16)),
                    )
                    .show(vp_ctx, |ui| {
                        ui.vertical(|ui| {
                            let ver = env!("CARGO_PKG_VERSION");
                            match kind {
                                InfoDialogKind::About => {
                                    ui.label(
                                        RichText::new(format!("OpalCam Screen Recorder v{ver}"))
                                            .strong()
                                            .size(16.0),
                                    );
                                    ui.add_space(6.0);
                                    ui.label(tr(
                                        th,
                                        "Lightweight native Windows screen, window, GIF & audio recorder written in Rust.",
                                        "โปรแกรมบันทึกหน้าจอ หน้าต่างโปรแกรม ภาพ GIF และเสียง สำหรับ Windows เขียนด้วย Rust ล้วน",
                                    ));
                                    ui.add_space(8.0);
                                    ui.label("Engine: DXGI Desktop Duplication + Media Foundation (H.264 / HEVC / AAC) + WASAPI");
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new(tr(
                                            th,
                                            "100% Free & Open Source (MIT License) — Zero ads, no time limit, no forced watermark.",
                                            "ฟรี 100% (MIT License) — ไม่มีโฆษณา ไม่จำกัดเวลา ไม่บังคับลายน้ำ",
                                        ))
                                        .color(Color32::from_rgb(20, 138, 66))
                                        .strong(),
                                    );
                                }
                                InfoDialogKind::LicenseFree => {
                                    ui.label(
                                        RichText::new(tr(
                                            th,
                                            "MIT License — 100% Free Forever",
                                            "สัญญาอนุญาต MIT — ใช้งานฟรี 100%",
                                        ))
                                        .strong()
                                        .size(15.0),
                                    );
                                    ui.add_space(8.0);
                                    ui.label(tr(
                                        th,
                                        "OpalCam is free for personal, educational, and commercial/work use with zero registration or purchase required.",
                                        "OpalCam ใช้งานได้ฟรีทั้งส่วนตัว การศึกษา และเชิงพาณิชย์/ที่ทำงาน ไม่ต้องลงทะเบียนหรือซื้อไลเซนส์",
                                    ));
                                    ui.add_space(8.0);
                                    ui.label("• Unlimited recording length");
                                    ui.label("• No forced watermark");
                                    ui.label("• H.264 / H.265 Smart Quality-VBR + VFR space saver included");
                                }
                                InfoDialogKind::Help => {
                                    ui.label(
                                        RichText::new(tr(
                                            th,
                                            "Quick Shortcuts & Guide",
                                            "คีย์ลัดและวิธีใช้งานอย่างย่อ",
                                        ))
                                        .strong()
                                        .size(15.0),
                                    );
                                    ui.add_space(8.0);
                                    let hk = &state.config.lock().unwrap().hotkeys;
                                    ui.label(format!(
                                        "• {} : {} / {}",
                                        hk.record_stop.label(),
                                        tr(th, "Start", "เริ่มอัด"),
                                        tr(th, "Stop recording", "หยุดอัด")
                                    ));
                                    ui.label(format!(
                                        "• {} : {}",
                                        hk.pause_resume.label(),
                                        tr(th, "Pause / Resume", "พัก / อัดต่อ")
                                    ));
                                    ui.label(format!(
                                        "• {} : {}",
                                        hk.screenshot.label(),
                                        tr(th, "Capture screenshot", "ถ่ายภาพหน้าจอ")
                                    ));
                                    ui.label(format!(
                                        "• {} : {}",
                                        hk.toggle_overlay.label(),
                                        tr(th, "Show / Hide green frame", "แสดง / ซ่อนกรอบเขียว")
                                    ));
                                    ui.label(format!(
                                        "• {} : {}",
                                        hk.open_folder.label(),
                                        tr(th, "Open saved folder", "เปิดโฟลเดอร์ที่บันทึก")
                                    ));
                                    ui.add_space(8.0);
                                    ui.label(tr(
                                        th,
                                        "Drag the green corners or center move icon to resize/move the capture frame cleanly.",
                                        "ลากจุดสี่เหลี่ยมสีเขียวที่ขอบหรือปุ่มลูกศรตรงกลางกรอบเพื่อปรับขนาดและย้ายพื้นที่บันทึกได้ทันที",
                                    ));
                                }
                            }
                        });
                    });
            });

            if close_info {
                self.info_dialog = None;
            }
        }

        committed
    }

    fn render_category_body(&mut self, ui: &mut egui::Ui, state: &Arc<AppState>, th: bool) {
        match self.category {
            OptionsCategory::Record => self.render_record_cat(ui, th),
            OptionsCategory::Sound => self.render_sound_cat(ui, state, th),
            OptionsCategory::Capture => self.render_capture_cat(ui, th),
            OptionsCategory::AnimatedGif => self.render_gif_cat(ui, th),
            OptionsCategory::Hotkeys => self.render_hotkeys_cat(ui, th),
            OptionsCategory::Effect => self.render_effect_cat(ui, th),
            OptionsCategory::Save => self.render_save_cat(ui, th),
            OptionsCategory::TimeLimit => self.render_timelimit_cat(ui, th),
            OptionsCategory::Watermark => self.render_watermark_cat(ui, th),
            OptionsCategory::Webcam => self.render_webcam_cat(ui, th),
            OptionsCategory::Performance => self.render_performance_cat(ui, th),
            OptionsCategory::Language => self.render_language_cat(ui, th),
        }
    }

    fn render_record_cat(&mut self, ui: &mut egui::Ui, th: bool) {
        // Sub-tabs matching oCam: General | Game | Resize | Recording area
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (tab, lbl) in [
                (RecordSubTab::General, tr(th, "General", "ทั่วไป")),
                (RecordSubTab::Game, tr(th, "Window", "หน้าต่าง")),
                (RecordSubTab::Resize, tr(th, "Resize", "ขนาด")),
                (RecordSubTab::RecordingArea, tr(th, "Recording area", "พื้นที่บันทึก")),
            ] {
                let active = self.record_subtab == tab;
                let fill = if active {
                    Color32::from_rgb(247, 248, 250)
                } else {
                    Color32::from_rgb(226, 228, 232)
                };
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(lbl).size(12.5).color(Color32::from_rgb(24, 24, 24)),
                        )
                        .fill(fill)
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(176, 176, 176)))
                        .corner_radius(CornerRadius {
                            nw: 3,
                            ne: 3,
                            sw: 0,
                            se: 0,
                        })
                        .min_size(Vec2::new(82.0, 26.0)),
                    )
                    .clicked()
                {
                    self.record_subtab = tab;
                }
            }
        });

        // Sub-tab body stacked cleanly below sub-tabs with explicit vertical layout
        egui::Frame::new()
            .fill(Color32::from_rgb(247, 248, 250))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(185, 185, 185)))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    match self.record_subtab {
                        RecordSubTab::General => {
                            ocam_checkbox(
                                ui,
                                &mut self.draft.capture_cursor,
                                tr(th, "Include the cursor", "รวมเคอร์เซอร์เมาส์ในวิดีโอ"),
                            );
                            ocam_checkbox(
                                ui,
                                &mut self.draft.always_on_top,
                                tr(th, "Always on top", "แสดงหน้าต่างอยู่บนสุดเสมอ"),
                            );
                            ocam_checkbox(
                                ui,
                                &mut self.draft.exclude_app_from_capture,
                                tr(
                                    th,
                                    "Hide OpalCam window from video recording",
                                    "ซ่อนหน้าต่าง OpalCam จากวิดีโอที่บันทึก",
                                ),
                            );
                            ocam_checkbox(
                                ui,
                                &mut self.draft.minimize_on_record,
                                tr(
                                    th,
                                    "Minimize app when recording starts",
                                    "ย่อหน้าต่างลงเมื่อเริ่มบันทึก",
                                ),
                            );

                            ui.add_space(4.0);
                            ocam_group_box(ui, tr(th, "Video", "วิดีโอ (Video)"), Color32::from_rgb(247, 248, 250), |ui| {
                                egui::Grid::new("record_video_grid")
                                    .num_columns(2)
                                    .spacing([12.0, 8.0])
                                    .show(ui, |ui| {
                                        ui.label("FPS :");
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::DragValue::new(&mut self.draft.fps)
                                                    .range(5..=60)
                                                    .speed(0.2),
                                            );
                                            for quick in [15u32, 30, 60] {
                                                ui.selectable_value(
                                                    &mut self.draft.fps,
                                                    quick,
                                                    format!("{quick}"),
                                                );
                                            }
                                        });
                                        ui.end_row();

                                        ui.label(tr(th, "Quality :", "คุณภาพ :"));
                                        let q_label = match self.draft.bitrate_kbps {
                                            0..=3_000 => tr(th, "Low", "ประหยัด"),
                                            3_001..=6_000 => tr(th, "Medium", "ปานกลาง"),
                                            6_001..=12_000 => tr(th, "High", "สูง (High)"),
                                            _ => tr(th, "Ultra", "สูงสุด (Ultra)"),
                                        };
                                        egui::ComboBox::from_id_salt("opt_quality_combo")
                                            .selected_text(q_label)
                                            .width(180.0)
                                            .show_ui(ui, |ui| {
                                                ui.selectable_value(&mut self.draft.bitrate_kbps, 2_500, tr(th, "Low", "ประหยัด"));
                                                ui.selectable_value(&mut self.draft.bitrate_kbps, 5_000, tr(th, "Medium", "ปานกลาง"));
                                                ui.selectable_value(&mut self.draft.bitrate_kbps, 8_000, tr(th, "High", "สูง (High)"));
                                                ui.selectable_value(&mut self.draft.bitrate_kbps, 18_000, tr(th, "Ultra", "สูงสุด (Ultra)"));
                                            });
                                        ui.end_row();

                                        ui.label(tr(th, "Codec :", "รูปแบบ :"));
                                        let hevc_ok = crate::encoder::mf_mp4::hevc_support_cached().unwrap_or(true);
                                        let codec_lbl = match self.draft.video_format {
                                            VideoFormat::Mp4Hevc => "MP4 (H.265 / HEVC)",
                                            VideoFormat::Mp4H264 => "MP4 (H.264)",
                                            VideoFormat::AnimatedGif => "GIF",
                                        };
                                        egui::ComboBox::from_id_salt("opt_codec_combo")
                                            .selected_text(codec_lbl)
                                            .width(180.0)
                                            .show_ui(ui, |ui| {
                                                ui.selectable_value(&mut self.draft.video_format, VideoFormat::Mp4H264, "MP4 (H.264)");
                                                if hevc_ok {
                                                    ui.selectable_value(&mut self.draft.video_format, VideoFormat::Mp4Hevc, "MP4 (H.265 / HEVC)");
                                                }
                                                ui.selectable_value(&mut self.draft.video_format, VideoFormat::AnimatedGif, "GIF");
                                            });
                                        ui.end_row();

                                        ui.label(tr(th, "Keyframe :", "คีย์เฟรม :"));
                                        ui.add(
                                            egui::Slider::new(&mut self.draft.keyframe_interval_secs, 1..=10)
                                                .suffix(tr(th, "s", " วิ")),
                                        );
                                        ui.end_row();
                                    });

                                ui.add_space(4.0);
                                ui.label(tr(
                                    th,
                                    "Decoder Resolution Compatibility:",
                                    "ความเข้ากันได้ของขนาดภาพ:",
                                ));
                                let align_lbl = match self.draft.resolution_alignment {
                                    ResolutionAlignment::Width8Height4 => tr(
                                        th,
                                        "Width Multiple of 8, Height is multiple of 4",
                                        "ความกว้างหาร 8 ลงตัว, ความสูงหาร 4 ลงตัว",
                                    ),
                                    ResolutionAlignment::Even2 => tr(
                                        th,
                                        "Multiple of 2 (Even pixel size)",
                                        "ขนาดเลขคู่ (หาร 2 ลงตัว)",
                                    ),
                                };
                                egui::ComboBox::from_id_salt("opt_align_combo")
                                    .selected_text(align_lbl)
                                    .width(340.0)
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.draft.resolution_alignment,
                                            ResolutionAlignment::Width8Height4,
                                            tr(
                                                th,
                                                "Width Multiple of 8, Height is multiple of 4",
                                                "ความกว้างหาร 8 ลงตัว, ความสูงหาร 4 ลงตัว",
                                            ),
                                        );
                                        ui.selectable_value(
                                            &mut self.draft.resolution_alignment,
                                            ResolutionAlignment::Even2,
                                            tr(
                                                th,
                                                "Multiple of 2 (Even pixel size)",
                                                "ขนาดเลขคู่ (หาร 2 ลงตัว)",
                                            ),
                                        );
                                    });

                                ui.add_space(4.0);
                                ui.label(tr(
                                    th,
                                    "Frame rate mode:",
                                    "โหมดอัตราเฟรม (ประหยัดพื้นที่):",
                                ));
                                let frm_lbl = if self.draft.smart_storage_saver {
                                    tr(
                                        th,
                                        "Variable frame rate ( fast / Smart Space Saver )",
                                        "Variable frame rate (เร็ว + ประหยัดพื้นที่สูงสุด)",
                                    )
                                } else {
                                    tr(th, "Constant frame rate (CFR)", "Constant frame rate (คงที่)")
                                };
                                egui::ComboBox::from_id_salt("opt_vfr_combo")
                                    .selected_text(frm_lbl)
                                    .width(340.0)
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.draft.smart_storage_saver,
                                            true,
                                            tr(
                                                th,
                                                "Variable frame rate ( fast / Smart Space Saver )",
                                                "Variable frame rate (เร็ว + ประหยัดพื้นที่สูงสุด)",
                                            ),
                                        );
                                        ui.selectable_value(
                                            &mut self.draft.smart_storage_saver,
                                            false,
                                            tr(th, "Constant frame rate (CFR)", "Constant frame rate (คงที่)"),
                                        );
                                    });
                            });
                        }
                        RecordSubTab::Game => {
                            ocam_checkbox(
                                ui,
                                &mut self.draft.show_fps_overlay,
                                tr(
                                    th,
                                    "Show FPS counter in recorded window",
                                    "แสดงตัวเลข FPS ในวิดีโอที่บันทึก",
                                ),
                            );
                            ui.add_space(6.0);
                            ui.label(tr(
                                th,
                                "Switch to the 'Window Recording' tab on the main bar to pick an application window to capture cleanly via PrintWindow/WGC.",
                                "เลือกแท็บ 'บันทึกหน้าต่าง' บนแถบด้านบนของโปรแกรมเพื่อเลือกหน้าต่างโปรแกรมที่ต้องการบันทึก",
                            ));
                        }
                        RecordSubTab::Resize => {
                            ui.label(
                                RichText::new(format!(
                                    "{}: {} x {}",
                                    tr(th, "Current Capture Size", "ขนาดปัจจุบัน"),
                                    self.draft.capture_rect.width,
                                    self.draft.capture_rect.height
                                ))
                                .strong(),
                            );
                            ui.add_space(4.0);
                            let monitors = enumerate_monitors();
                            let (mx, my, mw, mh) = monitors
                                .first()
                                .map(|m| (m.x, m.y, m.width, m.height))
                                .unwrap_or((0, 0, 1920, 1080));
                            let presets = [
                                (1920u32, 1080u32, "1920 x 1080 (Full HD)"),
                                (1280, 720, "1280 x 720 (HD)"),
                                (1024, 768, "1024 x 768 (4:3)"),
                                (854, 480, "854 x 480 (SD)"),
                                (640, 480, "640 x 480 (VGA)"),
                                (720, 1280, "720 x 1280 (9:16)"),
                            ];
                            egui::Grid::new("opt_resize_grid")
                                .num_columns(2)
                                .spacing([10.0, 8.0])
                                .show(ui, |ui| {
                                    for (idx, (w, h, lbl)) in presets.iter().enumerate() {
                                        if ocam_classic_button(ui, lbl, Vec2::new(196.0, 28.0)).clicked() {
                                            let cw = (*w).min((mw & !1).max(160));
                                            let ch = (*h).min((mh & !1).max(120));
                                            self.draft.capture_rect = CaptureRect {
                                                x: mx + ((mw as i32 - cw as i32) / 2).max(0),
                                                y: my + ((mh as i32 - ch as i32) / 2).max(0),
                                                width: cw,
                                                height: ch,
                                            }
                                            .aligned(self.draft.resolution_alignment);
                                            self.draft.overlay_visible = true;
                                        }
                                        if idx % 2 == 1 {
                                            ui.end_row();
                                        }
                                    }
                                });
                        }
                        RecordSubTab::RecordingArea => {
                            ocam_checkbox(
                                ui,
                                &mut self.draft.overlay_visible,
                                tr(th, "Show green capture frame (F4)", "แสดงกรอบสีเขียว (F4)"),
                            );
                            ui.add_space(6.0);
                            egui::Grid::new("opt_rect_grid")
                                .num_columns(4)
                                .spacing([10.0, 8.0])
                                .show(ui, |ui| {
                                    ui.label("X :");
                                    ui.add(egui::DragValue::new(&mut self.draft.capture_rect.x).speed(2.0));
                                    ui.label("Y :");
                                    ui.add(egui::DragValue::new(&mut self.draft.capture_rect.y).speed(2.0));
                                    ui.end_row();
                                    ui.label(tr(th, "Width :", "กว้าง :"));
                                    ui.add(
                                        egui::DragValue::new(&mut self.draft.capture_rect.width)
                                            .range(160..=7680)
                                            .speed(2.0),
                                    );
                                    ui.label(tr(th, "Height :", "สูง :"));
                                    ui.add(
                                        egui::DragValue::new(&mut self.draft.capture_rect.height)
                                            .range(120..=4320)
                                            .speed(2.0),
                                    );
                                    ui.end_row();
                                });
                            ui.add_space(6.0);
                            if ocam_classic_button(
                                ui,
                                tr(th, "Reset to Full Primary Monitor", "ตั้งเป็นเต็มหน้าจอหลัก"),
                                Vec2::new(220.0, 26.0),
                            )
                            .clicked()
                            {
                                let monitors = enumerate_monitors();
                                if let Some(m) = monitors.first() {
                                    self.draft.capture_rect = CaptureRect {
                                        x: m.x,
                                        y: m.y,
                                        width: m.width,
                                        height: m.height,
                                    }
                                    .aligned(self.draft.resolution_alignment);
                                    self.draft.overlay_visible = true;
                                }
                            }
                        }
                    }
                });
            });
    }

    fn render_sound_cat(&mut self, ui: &mut egui::Ui, state: &Arc<AppState>, th: bool) {
        let sys_peak = state.system_peak();
        let mic_peak = state.mic_peak();
        let speakers = state.speaker_devices.lock().unwrap().clone();
        let mics = state.mic_devices.lock().unwrap().clone();
        let refreshing = state.audio_refreshing.load(Ordering::Acquire);

        ui.horizontal(|ui| {
            ui.label(RichText::new(tr(th, "Audio Devices & Volumes", "อุปกรณ์เสียงและความดัง")).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let lbl = if refreshing {
                    tr(th, "Refreshing...", "กำลังรีเฟรช...")
                } else {
                    tr(th, "↻ Refresh Devices", "↻ รีเฟรชอุปกรณ์")
                };
                if ui.add_enabled(!refreshing, egui::Button::new(lbl)).clicked() {
                    state.request_audio_refresh();
                }
            });
        });

        ocam_group_box(ui, tr(th, "System Sound", "เสียงระบบ (ลำโพง)"), Color32::WHITE, |ui| {
            ui.horizontal(|ui| {
                ocam_checkbox(
                    ui,
                    &mut self.draft.record_system_audio,
                    tr(th, "Record system audio", "อัดเสียงจากระบบ"),
                );
                ui.add_space(6.0);
                draw_vu_meter(
                    ui,
                    if self.draft.record_system_audio {
                        crate::ui::vu_meter_level(sys_peak, self.draft.system_volume)
                    } else {
                        0.0
                    },
                    95.0,
                );
                ui.add(
                    egui::Slider::new(&mut self.draft.system_volume, 0.0..=2.0)
                        .show_value(false),
                );
                ui.label(format!("{:.0}%", self.draft.system_volume * 100.0));
            });
            ui.radio_value(
                &mut self.draft.selected_speaker_id,
                None,
                tr(
                    th,
                    "Auto — Capture all active speakers/headphones (Recommended)",
                    "อัตโนมัติ — จับเสียงลำโพง/หูฟังทุกตัว (แนะนำ)",
                ),
            );
            ui.radio_value(
                &mut self.draft.selected_speaker_id,
                Some("default".to_string()),
                tr(th, "Windows Default Speaker", "ลำโพงเริ่มต้นของ Windows"),
            );
            for d in &speakers {
                ui.radio_value(
                    &mut self.draft.selected_speaker_id,
                    Some(d.id.clone()),
                    truncate_str(&d.name, 52),
                );
            }
        });

        ocam_group_box(ui, tr(th, "Microphone", "ไมโครโฟน"), Color32::WHITE, |ui| {
            ui.horizontal(|ui| {
                ocam_checkbox(
                    ui,
                    &mut self.draft.record_mic_audio,
                    tr(th, "Record microphone", "อัดเสียงไมโครโฟน"),
                );
                ui.add_space(6.0);
                draw_vu_meter(
                    ui,
                    if self.draft.record_mic_audio {
                        crate::ui::vu_meter_level(mic_peak, self.draft.mic_volume)
                    } else {
                        0.0
                    },
                    95.0,
                );
                ui.add(
                    egui::Slider::new(&mut self.draft.mic_volume, 0.0..=4.0).show_value(false),
                );
                ui.label(format!("{:.0}%", self.draft.mic_volume * 100.0));
            });
            ui.radio_value(
                &mut self.draft.selected_mic_id,
                None,
                tr(
                    th,
                    "Auto — Capture all active microphones (Recommended)",
                    "อัตโนมัติ — จับเสียงไมค์ทุกตัวที่ใช้งาน (แนะนำ)",
                ),
            );
            ui.radio_value(
                &mut self.draft.selected_mic_id,
                Some("default".to_string()),
                tr(th, "Windows Default Microphone", "ไมโครโฟนเริ่มต้นของ Windows"),
            );
            for d in &mics {
                ui.radio_value(
                    &mut self.draft.selected_mic_id,
                    Some(d.id.clone()),
                    truncate_str(&d.name, 52),
                );
            }
        });

        // Live-preview selected speaker/microphone while Options -> Sound is open
        let sel_changed = {
            let mut c = state.config.lock().unwrap();
            if c.selected_speaker_id != self.draft.selected_speaker_id
                || c.selected_mic_id != self.draft.selected_mic_id
            {
                c.selected_speaker_id = self.draft.selected_speaker_id.clone();
                c.selected_mic_id = self.draft.selected_mic_id.clone();
                true
            } else {
                false
            }
        };
        if sel_changed {
            state.notify_audio_config_changed();
        }

        ocam_group_box(
            ui,
            tr(th, "Audio-only recording format", "รูปแบบไฟล์สำหรับโหมดอัดเสียงอย่างเดียว"),
            Color32::WHITE,
            |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(
                        &mut self.draft.audio_only_format,
                        AudioFormat::M4aAac,
                        "M4A (AAC Stereo 48kHz)",
                    );
                    ui.radio_value(
                        &mut self.draft.audio_only_format,
                        AudioFormat::WavPcm,
                        "WAV (Lossless PCM)",
                    );
                });
            },
        );
    }

    fn render_capture_cat(&mut self, ui: &mut egui::Ui, th: bool) {
        ocam_group_box(
            ui,
            tr(th, "Screenshot Settings", "ตั้งค่าการจับภาพหน้าจอ"),
            Color32::WHITE,
            |ui| {
                ocam_checkbox(
                    ui,
                    &mut self.draft.screenshot_include_cursor,
                    tr(th, "Include the cursor", "รวมเคอร์เซอร์เมาส์ในภาพที่จับ"),
                );
                ui.add_space(4.0);
                ui.label(tr(th, "Capture image file format:", "รูปแบบไฟล์ภาพหน้าจอ:"));
                let fmt_label = match self.draft.image_format {
                    ImageFormat::Png => "Portable network graphic images (*.png)",
                    ImageFormat::Jpeg => "JPEG compressed images (*.jpg)",
                    ImageFormat::Bmp => "Windows Bitmap images (*.bmp)",
                };
                egui::ComboBox::from_id_salt("opt_img_fmt_combo")
                    .selected_text(fmt_label)
                    .width(340.0)
                    .truncate()
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.draft.image_format,
                            ImageFormat::Png,
                            "Portable network graphic images (*.png)",
                        );
                        ui.selectable_value(
                            &mut self.draft.image_format,
                            ImageFormat::Jpeg,
                            "JPEG compressed images (*.jpg)",
                        );
                        ui.selectable_value(
                            &mut self.draft.image_format,
                            ImageFormat::Bmp,
                            "Windows Bitmap images (*.bmp)",
                        );
                    });
                if self.draft.image_format == ImageFormat::Jpeg {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(tr(th, "JPEG Quality:", "คุณภาพ JPEG:"));
                        let mut q = self.draft.jpeg_quality as u32;
                        if ui.add(egui::Slider::new(&mut q, 50..=100)).changed() {
                            self.draft.jpeg_quality = q as u8;
                        }
                    });
                }
            },
        );
    }

    fn render_gif_cat(&mut self, ui: &mut egui::Ui, th: bool) {
        ocam_group_box(
            ui,
            tr(th, "Animated GIF Settings", "ตั้งค่า GIF ภาพเคลื่อนไหว"),
            Color32::WHITE,
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(tr(th, "GIF Frame Rate (FPS):", "เฟรมเรต GIF (FPS):"));
                    ui.add(egui::Slider::new(&mut self.draft.gif_fps, 1..=15));
                });
                ui.add_space(4.0);
                ocam_checkbox(
                    ui,
                    &mut self.draft.gif_loop_infinite,
                    tr(th, "Loop animated GIF forever", "เล่นภาพ GIF วนซ้ำอัตโนมัติ"),
                );
            },
        );
    }

    fn render_hotkeys_cat(&mut self, ui: &mut egui::Ui, th: bool) {
        ocam_group_box(
            ui,
            tr(th, "Hotkey Settings", "ตั้งค่าคีย์ลัด (Hotkey Settings)"),
            Color32::WHITE,
            |ui| {
                let mut rows: [(HotkeyTarget, bool, &str, KeyBinding); 6] = [
                    (
                        HotkeyTarget::RecordStop,
                        self.draft.hotkeys.record_stop_enabled,
                        tr(th, "Record :", "บันทึก / หยุด :"),
                        self.draft.hotkeys.record_stop.clone(),
                    ),
                    (
                        HotkeyTarget::PauseResume,
                        self.draft.hotkeys.pause_resume_enabled,
                        tr(th, "Pause :", "พัก / ทำต่อ :"),
                        self.draft.hotkeys.pause_resume.clone(),
                    ),
                    (
                        HotkeyTarget::Screenshot,
                        self.draft.hotkeys.screenshot_enabled,
                        tr(th, "Capture :", "จับภาพหน้าจอ :"),
                        self.draft.hotkeys.screenshot.clone(),
                    ),
                    (
                        HotkeyTarget::ToggleOverlay,
                        self.draft.hotkeys.toggle_overlay_enabled,
                        tr(th, "Target :", "ซ่อน/แสดงกรอบ :"),
                        self.draft.hotkeys.toggle_overlay.clone(),
                    ),
                    (
                        HotkeyTarget::ToggleFps,
                        self.draft.hotkeys.toggle_fps_enabled,
                        tr(th, "Show/Hide FPS :", "แสดง/ซ่อน FPS :"),
                        self.draft.hotkeys.toggle_fps.clone(),
                    ),
                    (
                        HotkeyTarget::OpenFolder,
                        self.draft.hotkeys.open_folder_enabled,
                        tr(th, "Open Folder :", "เปิดโฟลเดอร์ :"),
                        self.draft.hotkeys.open_folder.clone(),
                    ),
                ];

                egui::Grid::new("opt_hotkeys_grid")
                    .num_columns(3)
                    .spacing([8.0, 8.0])
                    .show(ui, |ui| {
                        for (target, enabled, label, kb) in &mut rows {
                            ocam_checkbox(ui, enabled, "");
                            ui.add_sized(
                                Vec2::new(148.0, 22.0),
                                egui::Label::new(*label),
                            );
                            let is_cap = self.capturing_hotkey == Some(*target);
                            let txt = if is_cap {
                                tr(th, "Press key (Esc cancel)...", "กดคีย์ใหม่ (Esc ยกเลิก)...")
                            } else {
                                &kb.label()
                            };
                            let fill = if *enabled {
                                Color32::WHITE
                            } else {
                                Color32::from_rgb(240, 240, 240)
                            };
                            let fg = if *enabled {
                                Color32::from_rgb(20, 20, 20)
                            } else {
                                Color32::from_rgb(130, 130, 130)
                            };
                            let resp = ui.add_enabled(
                                *enabled,
                                egui::Button::new(RichText::new(txt).color(fg).size(12.5))
                                    .fill(fill)
                                    .stroke(Stroke::new(
                                        1.0_f32,
                                        if is_cap {
                                            Color32::from_rgb(232, 118, 62)
                                        } else {
                                            Color32::from_rgb(168, 173, 180)
                                        },
                                    ))
                                    .corner_radius(CornerRadius::ZERO)
                                    .min_size(Vec2::new(205.0, 25.0)),
                            );
                            if resp.clicked() {
                                self.capturing_hotkey = Some(*target);
                            }
                            ui.end_row();
                        }
                    });

                self.draft.hotkeys.record_stop_enabled = rows[0].1;
                self.draft.hotkeys.pause_resume_enabled = rows[1].1;
                self.draft.hotkeys.screenshot_enabled = rows[2].1;
                self.draft.hotkeys.toggle_overlay_enabled = rows[3].1;
                self.draft.hotkeys.toggle_fps_enabled = rows[4].1;
                self.draft.hotkeys.open_folder_enabled = rows[5].1;

                ui.add_space(6.0);
                ui.label(
                    RichText::new(tr(
                        th,
                        "Tip: Click any enabled key box above, then press your new key combination.",
                        "คำแนะนำ: คลิกที่ช่องคีย์ด้านบนแล้วกดปุ่มลัดใหม่ที่ต้องการเปลี่ยน",
                    ))
                    .size(11.5)
                    .color(Color32::from_rgb(100, 105, 112)),
                );
            },
        );
    }

    fn render_effect_cat(&mut self, ui: &mut egui::Ui, th: bool) {
        ocam_group_box(ui, tr(th, "Mouse Effects", "เอฟเฟกต์เมาส์"), Color32::WHITE, |ui| {
            ocam_checkbox(
                ui,
                &mut self.draft.cursor_highlight,
                tr(th, "Add cursor highlight halo", "เพิ่มวงกลมไฮไลต์เคอร์เซอร์"),
            );
            if self.draft.cursor_highlight {
                ui.horizontal(|ui| {
                    ui.label(tr(th, "Highlight radius :", "รัศมีไฮไลต์ :"));
                    ui.add(egui::Slider::new(
                        &mut self.draft.cursor_highlight_radius,
                        12..=60,
                    ));
                    ui.label(tr(th, "Color :", "สี :"));
                    ui.color_edit_button_srgba_unmultiplied(&mut self.draft.cursor_highlight_color);
                });
            }
            ui.add_space(6.0);
            ocam_checkbox(
                ui,
                &mut self.draft.click_effects,
                tr(th, "Show mouse click ripple effect", "แสดงวงคลื่นเมื่อคลิกเมาส์"),
            );
            if self.draft.click_effects {
                ui.horizontal(|ui| {
                    ui.label(tr(th, "Left click :", "คลิกซ้าย :"));
                    ui.color_edit_button_srgb(&mut self.draft.left_click_color);
                    ui.add_space(12.0);
                    ui.label(tr(th, "Right click :", "คลิกขวา :"));
                    ui.color_edit_button_srgb(&mut self.draft.right_click_color);
                });
            }
        });
    }

    fn render_save_cat(&mut self, ui: &mut egui::Ui, th: bool) {
        ocam_group_box(
            ui,
            tr(th, "Save Folder & File Naming", "โฟลเดอร์และการตั้งชื่อไฟล์"),
            Color32::WHITE,
            |ui| {
                ui.label(tr(
                    th,
                    "Output path:",
                    "โฟลเดอร์สำหรับบันทึก (Output path):",
                ));
                ui.horizontal(|ui| {
                    let mut path_str = self.draft.output_dir.to_string_lossy().to_string();
                    let te_w = (ui.available_width() - 96.0).max(180.0);
                    let te = ui.add_sized(
                        Vec2::new(te_w, 25.0),
                        egui::TextEdit::singleline(&mut path_str),
                    );
                    if te.changed() {
                        self.draft.output_dir = PathBuf::from(path_str);
                    }
                    let picker_busy = self.folder_picker_open.load(Ordering::Acquire);
                    if ui
                        .add_enabled(
                            !picker_busy,
                            egui::Button::new(tr(th, "Browse...", "เลือก...")).min_size(Vec2::new(84.0, 25.0)),
                        )
                        .clicked()
                    {
                        let start_dir = self.draft.output_dir.clone();
                        let slot = self.pending_folder_pick.clone();
                        let flag = self.folder_picker_open.clone();
                        flag.store(true, Ordering::Release);
                        std::thread::spawn(move || {
                            if let Some(folder) =
                                rfd::FileDialog::new().set_directory(&start_dir).pick_folder()
                            {
                                *slot.lock().unwrap() = Some(folder);
                            }
                            flag.store(false, Ordering::Release);
                        });
                    }
                });

                ui.add_space(8.0);
                ui.label(tr(th, "FileName format:", "รูปแบบชื่อไฟล์ (FileName):"));
                let tmpl_lbl = match self.draft.filename_template {
                    FilenameTemplate::PrefixDateTimeMs => "<Prefix>_<YYYY_MM_DD_HH_NN_SS_Z>",
                    FilenameTemplate::PrefixDateTime => "<Prefix>_<YYYY-MM-DD_HH-MM-SS>",
                    FilenameTemplate::PrefixNumber => "<Prefix>_<0001>",
                };
                egui::ComboBox::from_id_salt("opt_filename_tmpl")
                    .selected_text(tmpl_lbl)
                    .width((ui.available_width() - 12.0).min(360.0))
                    .truncate()
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.draft.filename_template,
                            FilenameTemplate::PrefixDateTimeMs,
                            "<Prefix>_<YYYY_MM_DD_HH_NN_SS_Z>",
                        );
                        ui.selectable_value(
                            &mut self.draft.filename_template,
                            FilenameTemplate::PrefixDateTime,
                            "<Prefix>_<YYYY-MM-DD_HH-MM-SS>",
                        );
                        ui.selectable_value(
                            &mut self.draft.filename_template,
                            FilenameTemplate::PrefixNumber,
                            "<Prefix>_<0001>",
                        );
                    });

                ui.add_space(6.0);
                egui::Grid::new("opt_save_naming_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label(tr(th, "Prefix :", "คำนำหน้าชื่อไฟล์ :"));
                        ui.add_sized(
                            Vec2::new(190.0, 23.0),
                            egui::TextEdit::singleline(&mut self.draft.filename_prefix),
                        );
                        ui.end_row();

                        ui.label(tr(th, "Start number at :", "เริ่มต้นตัวเลขที่ :"));
                        ui.add(
                            egui::DragValue::new(&mut self.draft.file_start_number)
                                .range(1..=9999),
                        );
                        ui.end_row();
                    });

                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(Color32::from_rgb(243, 246, 250))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(212, 218, 228)))
                    .corner_radius(CornerRadius::same(3))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(200.0));
                        ui.label(
                            RichText::new(format!(
                                "{} : {}",
                                tr(th, "Example FileName", "ตัวอย่างชื่อไฟล์"),
                                self.draft.preview_filename("mp4")
                            ))
                            .size(12.5)
                            .color(Color32::from_rgb(24, 52, 92)),
                        );
                    });
            },
        );
    }

    fn render_timelimit_cat(&mut self, ui: &mut egui::Ui, th: bool) {
        ocam_group_box(
            ui,
            tr(th, "Recording Time Limit", "จำกัดเวลาในการบันทึก"),
            Color32::WHITE,
            |ui| {
                let mut has_limit = self.draft.auto_stop_secs.is_some();
                if ocam_checkbox(
                    ui,
                    &mut has_limit,
                    tr(
                        th,
                        "Automatically stop recording after:",
                        "หยุดการบันทึกอัตโนมัติเมื่อครบเวลา:",
                    ),
                ) {
                    self.draft.auto_stop_secs = if has_limit { Some(600) } else { None };
                }
                if let Some(total) = &mut self.draft.auto_stop_secs {
                    let mut h = (*total / 3600) as u32;
                    let mut m = ((*total % 3600) / 60) as u32;
                    let mut s = (*total % 60) as u32;
                    ui.horizontal(|ui| {
                        ui.label(tr(th, "Hours:", "ชั่วโมง:"));
                        let ch = ui.add(egui::DragValue::new(&mut h).range(0..=24)).changed();
                        ui.label(tr(th, "Min:", "นาที:"));
                        let cm = ui.add(egui::DragValue::new(&mut m).range(0..=59)).changed();
                        ui.label(tr(th, "Sec:", "วินาที:"));
                        let cs = ui.add(egui::DragValue::new(&mut s).range(0..=59)).changed();
                        if ch || cm || cs {
                            *total = ((h as u64) * 3600 + (m as u64) * 60 + (s as u64)).max(5);
                        }
                    });
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(tr(th, "Countdown before recording:", "นับถอยหลังก่อนเริ่มบันทึก:"));
                    ui.selectable_value(&mut self.draft.countdown_secs, 0, "0s");
                    ui.selectable_value(&mut self.draft.countdown_secs, 3, "3s");
                    ui.selectable_value(&mut self.draft.countdown_secs, 5, "5s");
                });
            },
        );
    }

    fn render_watermark_cat(&mut self, ui: &mut egui::Ui, th: bool) {
        ocam_group_box(ui, tr(th, "Watermark", "ตั้งค่าลายน้ำ"), Color32::WHITE, |ui| {
            ocam_checkbox(
                ui,
                &mut self.draft.watermark_enabled,
                tr(
                    th,
                    "Enable custom watermark (OFF by default)",
                    "เปิดใช้ลายน้ำกำหนดเอง (ปิดไว้เป็นค่าเริ่มต้น)",
                ),
            );
            if !self.draft.watermark_enabled {
                ui.label(
                    RichText::new(tr(
                        th,
                        "Your recordings stay 100% clean with no forced watermark. Check above only if you want your own logo/text overlay.",
                        "เมื่อปิดไว้ วิดีโอที่บันทึกจะไม่มีลายน้ำใดๆ (ฟรี 100%) ติ๊กด้านบนเฉพาะกรณีต้องการใส่โลโก้หรือข้อความของคุณเอง",
                    ))
                    .size(12.0)
                    .color(Color32::from_rgb(95, 102, 112)),
                );
            } else {
                ui.add_space(4.0);
                egui::Grid::new("opt_watermark_grid")
                    .num_columns(2)
                    .spacing([10.0, 8.0])
                    .show(ui, |ui| {
                        ui.label(tr(th, "Text :", "ข้อความลายน้ำ :"));
                        ui.text_edit_singleline(&mut self.draft.watermark_text);
                        ui.end_row();

                        ui.label(tr(th, "Image PNG/JPG :", "รูปภาพ PNG/JPG :"));
                        ui.horizontal(|ui| {
                            let busy = self.watermark_picker_open.load(Ordering::Acquire);
                            if ui
                                .add_enabled(
                                    !busy,
                                    egui::Button::new(tr(th, "Browse...", "เลือกไฟล์...")),
                                )
                                .clicked()
                            {
                                let slot = self.pending_watermark_pick.clone();
                                let flag = self.watermark_picker_open.clone();
                                flag.store(true, Ordering::Release);
                                std::thread::spawn(move || {
                                    if let Some(p) = rfd::FileDialog::new()
                                        .add_filter("Image", &["png", "jpg", "jpeg"])
                                        .pick_file()
                                    {
                                        *slot.lock().unwrap() = Some(p);
                                    }
                                    flag.store(false, Ordering::Release);
                                });
                            }
                            if self.draft.watermark_image_path.is_some()
                                && ui.button(tr(th, "Clear", "ล้าง")).clicked()
                            {
                                self.draft.watermark_image_path = None;
                            }
                        });
                        ui.end_row();
                    });

                if let Some(p) = &self.draft.watermark_image_path {
                    ui.label(
                        RichText::new(truncate_str(p, 54))
                            .size(11.0)
                            .color(Color32::from_rgb(90, 95, 102)),
                    );
                }

                ui.horizontal(|ui| {
                    ui.label(tr(th, "Position :", "ตำแหน่ง :"));
                    for (pos, name) in [
                        (WatermarkPos::TopLeft, "TL"),
                        (WatermarkPos::TopRight, "TR"),
                        (WatermarkPos::BottomLeft, "BL"),
                        (WatermarkPos::BottomRight, "BR"),
                        (WatermarkPos::Center, "Center"),
                    ] {
                        ui.selectable_value(&mut self.draft.watermark_pos, pos, name);
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(tr(th, "Opacity :", "ความทึบ :"));
                    ui.add(egui::Slider::new(&mut self.draft.watermark_opacity, 0.1..=1.0));
                });
            }
        });
    }

    fn render_webcam_cat(&mut self, ui: &mut egui::Ui, th: bool) {
        ocam_group_box(ui, tr(th, "Webcam", "เว็บแคม (Webcam)"), Color32::WHITE, |ui| {
            ocam_checkbox(
                ui,
                &mut self.draft.webcam_overlay_enabled,
                tr(
                    th,
                    "Prefer Webcam PiP slot layout",
                    "จัดเตรียมตำแหน่งหน้าต่างกล้องเว็บแคม",
                ),
            );
            ui.horizontal(|ui| {
                ui.label(tr(th, "Corner :", "ตำแหน่งมุม :"));
                for (pos, name) in [
                    (WatermarkPos::BottomRight, "BR"),
                    (WatermarkPos::BottomLeft, "BL"),
                    (WatermarkPos::TopRight, "TR"),
                    (WatermarkPos::TopLeft, "TL"),
                ] {
                    ui.selectable_value(&mut self.draft.webcam_pos, pos, name);
                }
            });
            ui.horizontal(|ui| {
                ui.label(tr(th, "Size (%) :", "ขนาด (%) :"));
                ui.add(egui::Slider::new(&mut self.draft.webcam_size_pct, 15..=40));
            });
            ui.add_space(6.0);
            if ocam_classic_button(
                ui,
                tr(th, "Open Windows Camera Preview", "เปิดหน้าต่างกล้อง Windows"),
                Vec2::new(230.0, 27.0),
            )
            .clicked()
            {
                unsafe {
                    let _ = ShellExecuteW(
                        None,
                        w!("open"),
                        w!("microsoft.windows.camera:"),
                        None,
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    );
                }
            }
        });
    }

    fn render_performance_cat(&mut self, ui: &mut egui::Ui, th: bool) {
        ocam_group_box(
            ui,
            tr(th, "Encoding & Performance", "ประสิทธิภาพการเข้ารหัส"),
            Color32::WHITE,
            |ui| {
                ocam_checkbox(
                    ui,
                    &mut self.draft.prefer_hardware_encoder,
                    tr(
                        th,
                        "Use GPU Hardware Acceleration (NVENC / QuickSync / AMF) when available",
                        "ใช้การเร่งความเร็วด้วยการ์ดจอ (GPU) อัตโนมัติ",
                    ),
                );
                ocam_checkbox(
                    ui,
                    &mut self.draft.smart_storage_saver,
                    tr(
                        th,
                        "Smart Space Saver (Quality VBR + High Profile + Static Frame Deduplication)",
                        "โหมดประหยัดพื้นที่อัจฉริยะ (Smart Quality-VBR + ข้ามเฟรมซ้ำ คมชัดเท่าเดิม)",
                    ),
                );
                ui.add_space(6.0);
                let hevc_ok = crate::encoder::mf_mp4::hevc_support_cached().unwrap_or(false);
                ui.label(format!(
                    "HEVC (H.265) MFT : {}",
                    if hevc_ok {
                        tr(th, "Available on this PC", "พร้อมใช้งานบนเครื่องนี้")
                    } else {
                        tr(th, "Not installed / unavailable", "ไม่พร้อมใช้งานบนเครื่องนี้")
                    }
                ));
            },
        );
    }

    fn render_language_cat(&mut self, ui: &mut egui::Ui, _th: bool) {
        let th_cur = self.draft.language == UiLanguage::Thai;
        ocam_group_box(
            ui,
            tr(th_cur, "Language settings", "ตั้งค่าภาษา (Language settings)"),
            Color32::WHITE,
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(tr(th_cur, "Language :", "ภาษา (Language) :"));
                    let lang_lbl = match self.draft.language {
                        UiLanguage::English => "English",
                        UiLanguage::Thai => "ไทย (Thai)",
                    };
                    egui::ComboBox::from_id_salt("opt_lang_combo")
                        .selected_text(lang_lbl)
                        .width(210.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.draft.language, UiLanguage::English, "English");
                            ui.selectable_value(&mut self.draft.language, UiLanguage::Thai, "ไทย (Thai)");
                        });
                });
                ui.add_space(8.0);
                ui.label("OpalCam Project (MIT License — 100% Free)");
                ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
            },
        );
    }
}

fn ocam_sidebar_item(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let desired = Vec2::new(ui.available_width(), 29.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if selected {
            Color32::from_rgb(255, 246, 214)
        } else if response.hovered() {
            Color32::from_rgb(244, 246, 250)
        } else {
            Color32::TRANSPARENT
        };
        let stroke = if selected {
            Stroke::new(1.0_f32, Color32::from_rgb(235, 208, 138))
        } else {
            Stroke::NONE
        };
        let painter = ui.painter();
        painter.rect(rect, CornerRadius::same(2), fill, stroke, egui::StrokeKind::Inside);
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            Color32::from_rgb(20, 20, 20),
        );
    }
    response
}

fn ocam_checkbox(ui: &mut egui::Ui, checked: &mut bool, label: &str) -> bool {
    let wrap_w = (ui.available_width() - 26.0).max(120.0);
    let text_galley = if label.is_empty() {
        None
    } else {
        Some(ui.painter().layout(
            label.to_string(),
            egui::FontId::proportional(13.0),
            Color32::from_rgb(20, 20, 20),
            wrap_w,
        ))
    };
    let text_w = text_galley.as_ref().map(|g| g.size().x + 7.0).unwrap_or(0.0);
    let row_h = text_galley.as_ref().map(|g| g.size().y.max(20.0) + 2.0).unwrap_or(20.0);
    let desired = Vec2::new(16.0 + text_w, row_h);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    let mut changed = false;
    if response.clicked() {
        *checked = !*checked;
        changed = true;
    }
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let box_rect = Rect::from_min_size(
            Pos2::new(rect.left(), rect.top() + (row_h - 15.0) * 0.5),
            Vec2::splat(15.0),
        );
        let (fill, stroke) = if *checked {
            (
                Color32::from_rgb(234, 122, 62),
                Stroke::new(1.0_f32, Color32::from_rgb(162, 74, 28)),
            )
        } else {
            (
                Color32::WHITE,
                Stroke::new(
                    1.0_f32,
                    if response.hovered() {
                        Color32::from_rgb(100, 100, 100)
                    } else {
                        Color32::from_rgb(150, 150, 150)
                    },
                ),
            )
        };
        painter.rect(box_rect, CornerRadius::same(2), fill, stroke, egui::StrokeKind::Inside);
        if *checked {
            let p1 = Pos2::new(box_rect.left() + 3.2, box_rect.center().y + 0.5);
            let p2 = Pos2::new(box_rect.left() + 6.2, box_rect.bottom() - 3.5);
            let p3 = Pos2::new(box_rect.right() - 3.0, box_rect.top() + 3.5);
            painter.line_segment([p1, p2], Stroke::new(2.0_f32, Color32::from_rgb(35, 18, 8)));
            painter.line_segment([p2, p3], Stroke::new(2.0_f32, Color32::from_rgb(35, 18, 8)));
        }
        if let Some(g) = text_galley {
            painter.galley(
                Pos2::new(box_rect.right() + 7.0, rect.top() + (row_h - g.size().y) * 0.5),
                g,
                Color32::from_rgb(20, 20, 20),
            );
        }
    }
    changed
}

fn ocam_group_box(
    ui: &mut egui::Ui,
    title: &str,
    _bg_hint: Color32,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let galley = ui.painter().layout_no_wrap(
        format!(" {title} "),
        egui::FontId::proportional(12.5),
        Color32::from_rgb(35, 35, 35),
    );
    let title_w = galley.size().x;
    let title_h = galley.size().y;

    ui.add_space(title_h * 0.45);
    let frame_resp = egui::Frame::new()
        .stroke(Stroke::NONE)
        .inner_margin(egui::Margin {
            left: 12,
            right: 12,
            top: 14,
            bottom: 10,
        })
        .show(ui, |ui| {
            let inner_w = (ui.available_width() - 2.0).max(200.0);
            ui.vertical(|ui| {
                ui.set_width(inner_w);
                ui.spacing_mut().item_spacing.y = 6.0;
                add_contents(ui);
            });
        });

    let r = frame_resp.response.rect;
    let title_left = r.left() + 10.0;
    let title_right = (title_left + title_w).min(r.right() - 6.0);
    let stroke = Stroke::new(1.0_f32, Color32::from_rgb(192, 196, 202));
    let painter = ui.painter();

    // Split top border cleanly around title so no background box mismatch is possible
    if title_left > r.left() {
        painter.line_segment([r.left_top(), Pos2::new(title_left, r.top())], stroke);
    }
    if title_right < r.right() {
        painter.line_segment([Pos2::new(title_right, r.top()), r.right_top()], stroke);
    }
    painter.line_segment([r.left_top(), r.left_bottom()], stroke);
    painter.line_segment([r.right_top(), r.right_bottom()], stroke);
    painter.line_segment([r.left_bottom(), r.right_bottom()], stroke);

    painter.galley(
        Pos2::new(title_left, r.top() - title_h * 0.52),
        galley,
        Color32::from_rgb(35, 35, 35),
    );
}

fn ocam_classic_button(ui: &mut egui::Ui, label: &str, size: Vec2) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let down = response.is_pointer_button_down_on();
        let fill = if down {
            Color32::from_rgb(206, 224, 244)
        } else if hovered {
            Color32::from_rgb(229, 241, 251)
        } else {
            Color32::from_rgb(225, 225, 225)
        };
        let border = if hovered || down {
            Stroke::new(1.0_f32, Color32::from_rgb(0, 120, 215))
        } else {
            Stroke::new(1.0_f32, Color32::from_rgb(173, 173, 173))
        };
        let painter = ui.painter();
        painter.rect(rect, CornerRadius::same(3), fill, border, egui::StrokeKind::Inside);
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            Color32::from_rgb(20, 20, 20),
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_12_options_categories_vertical_layout_no_horizontal_overflow() {
        let ctx = egui::Context::default();
        crate::install_system_fonts(&ctx);
        ctx.set_visuals(egui::Visuals::light());
        let state = Arc::new(AppState::new(AppConfig::default()));
        let mut dlg = OptionsDialogState::default();

        for lang in [UiLanguage::English, UiLanguage::Thai] {
            dlg.draft.language = lang;
            for cat in OptionsCategory::ALL {
                let sub_tabs: &[RecordSubTab] = if cat == OptionsCategory::Record {
                    &[
                        RecordSubTab::General,
                        RecordSubTab::Game,
                        RecordSubTab::Resize,
                        RecordSubTab::RecordingArea,
                    ]
                } else {
                    &[RecordSubTab::General]
                };

                for &sub in sub_tabs {
                    dlg.category = cat;
                    dlg.record_subtab = sub;
                    let mut final_out = None;
                    for _ in 0..2 {
                        let out = ctx.run(
                            egui::RawInput {
                                screen_rect: Some(Rect::from_min_size(
                                    Pos2::ZERO,
                                    Vec2::new(680.0, 535.0),
                                )),
                                ..Default::default()
                            },
                            |c| {
                                dlg.render_options_ui(c, &state);
                            },
                        );
                        final_out = Some(out);
                    }
                    let out = final_out.unwrap();
                    let mut max_x = 0.0f32;
                    let mut min_y_right = f32::INFINITY;
                    let mut max_y_right = f32::NEG_INFINITY;

                    fn visit_shape(
                        shape: &egui::epaint::Shape,
                        max_x: &mut f32,
                        min_y_right: &mut f32,
                        max_y_right: &mut f32,
                    ) {
                        if let egui::epaint::Shape::Vec(items) = shape {
                            for s in items {
                                visit_shape(s, max_x, min_y_right, max_y_right);
                            }
                            return;
                        }
                        let bb = shape.visual_bounding_rect();
                        if !bb.is_positive() || bb.width() > 670.0 {
                            return;
                        }
                        // Inspect actual controls/labels inside right pane (left sidebar ends at x=156)
                        if bb.min.x >= 170.0 && bb.max.y < 480.0 && bb.height() < 120.0 {
                            *max_x = max_x.max(bb.max.x);
                            *min_y_right = min_y_right.min(bb.min.y);
                            *max_y_right = max_y_right.max(bb.max.y);
                        }
                    }

                    for clipped in &out.shapes {
                        visit_shape(&clipped.shape, &mut max_x, &mut min_y_right, &mut max_y_right);
                    }

                    let y_span = max_y_right - min_y_right;
                    assert!(
                        max_x <= 676.0,
                        "lang={lang:?} cat={cat:?} sub={sub:?} overflowed horizontally: max_x={max_x}"
                    );
                    assert!(
                        y_span >= 70.0,
                        "lang={lang:?} cat={cat:?} sub={sub:?} collapsed vertically: y_span={y_span} (min={min_y_right}, max={max_y_right})"
                    );
                }
            }
        }
    }
}
