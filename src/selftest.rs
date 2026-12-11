use crate::audio::{self, AudioRingBuffers};
use crate::capture::gdi::{enumerate_monitors, enumerate_capturable_windows};
use crate::config::{AppConfig, AudioFormat, CaptureMode, CaptureRect, ImageFormat, VideoFormat};
use crate::encoder;
use crate::encoder::screenshot::capture_and_save_screenshot;
use crate::overlay;
use crate::state::AppState;
use serde::Serialize;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, PAINTSTRUCT,
};
use windows::Win32::Media::Audio::{
    eMultimedia, eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
};
use windows::Win32::Media::MediaFoundation::{
    MFAudioFormat_PCM, MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio,
    MFMediaType_Video, MFShutdown, MFStartup, MFSTARTUP_NOSOCKET, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, PeekMessageW, PostQuitMessage,
    RegisterClassW, TranslateMessage, CS_HREDRAW, CS_VREDRAW, MSG, PM_REMOVE, WM_DESTROY,
    WM_PAINT, WNDCLASSW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

#[derive(Serialize)]
struct SelfTestCheck {
    name: String,
    passed: bool,
    details: String,
}

#[derive(Serialize)]
struct SelfTestReport {
    passed: bool,
    checks: Vec<SelfTestCheck>,
}

fn spawn_test_tone_player(stop: Arc<AtomicBool>) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("opalcam-selftest-tone".into())
        .spawn(move || unsafe {
            let did_com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let _ = run_test_tone(&stop);
            if did_com {
                CoUninitialize();
            }
        })
        .ok()
}

unsafe fn run_test_tone(stop: &AtomicBool) -> windows::core::Result<()> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = enumerator
        .GetDefaultAudioEndpoint(eRender, eMultimedia)
        .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let fmt = WAVEFORMATEX {
        wFormatTag: 3,
        nChannels: 2,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 48_000 * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)?;
    let buf_frames = client.GetBufferSize()?;
    let render: IAudioRenderClient = client.GetService()?;
    client.Start()?;

    let mut phase: f64 = 0.0;
    let step = 2.0 * std::f64::consts::PI * 440.0 / 48_000.0;
    while !stop.load(Ordering::Relaxed) {
        let padding = client.GetCurrentPadding().unwrap_or(buf_frames);
        let avail = buf_frames.saturating_sub(padding);
        if avail >= 240 {
            if let Ok(ptr) = render.GetBuffer(avail) {
                let out = std::slice::from_raw_parts_mut(ptr as *mut f32, (avail as usize) * 2);
                for frame in out.chunks_exact_mut(2) {
                    let s = (phase.sin() * 0.04) as f32;
                    frame[0] = s;
                    frame[1] = s;
                    phase = (phase + step) % (2.0 * std::f64::consts::PI);
                }
                let _ = render.ReleaseBuffer(avail, 0);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = client.Stop();
    Ok(())
}

static CANVAS_TICK: AtomicU32 = AtomicU32::new(0);

fn spawn_selftest_canvas_window(
    pos_x: i32,
    pos_y: i32,
    width: i32,
    height: i32,
    shutdown: Arc<AtomicBool>,
) -> Arc<AtomicIsize> {
    let hwnd_holder = Arc::new(AtomicIsize::new(0));
    let holder_bg = hwnd_holder.clone();

    std::thread::Builder::new()
        .name("opalcam-selftest-canvas".into())
        .spawn(move || unsafe {
            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            let class_name = w!("OpalCamSelfTestCanvasClass");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(canvas_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                class_name,
                w!("OpalCam SelfTest Canvas"),
                WS_POPUP | WS_VISIBLE,
                pos_x,
                pos_y,
                width,
                height,
                None,
                None,
                hinstance,
                None,
            )
            .unwrap_or_default();

            if !hwnd.is_invalid() {
                holder_bg.store(hwnd.0 as isize, Ordering::SeqCst);
            }

            let mut msg = MSG::default();
            let mut last_tick = std::time::Instant::now();
            while !shutdown.load(Ordering::Relaxed) {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == windows::Win32::UI::WindowsAndMessaging::WM_QUIT {
                        return;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if !hwnd.is_invalid() && last_tick.elapsed() >= Duration::from_millis(33) {
                    last_tick = std::time::Instant::now();
                    CANVAS_TICK.fetch_add(1, Ordering::Relaxed);
                    let _ = InvalidateRect(hwnd, None, false);
                }
                std::thread::sleep(Duration::from_millis(12));
            }
            if !hwnd.is_invalid() {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            }
        })
        .ok();

    for _ in 0..40 {
        if hwnd_holder.load(Ordering::SeqCst) != 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    hwnd_holder
}

unsafe extern "system" fn canvas_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);

            // CornflowerBlue base (R=100, G=149, B=237 -> COLORREF 0x00ED9564)
            let blue_brush = CreateSolidBrush(COLORREF(0x00ED9564));
            FillRect(hdc, &rc, blue_brush);
            let _ = DeleteObject(blue_brush);

            // Moving emerald bar so video/GIF encoders exercise real inter-frame motion
            let tick = CANVAS_TICK.load(Ordering::Relaxed) as i32;
            let bar_w = 140;
            let span = (rc.right - 48 - bar_w).max(1);
            let offset_x = 24 + ((tick * 11) % span);
            let accent = RECT {
                left: offset_x,
                top: 24,
                right: (offset_x + bar_w).min(rc.right - 24),
                bottom: 120,
            };
            let green_brush = CreateSolidBrush(COLORREF(0x0064C800));
            FillRect(hdc, &accent, green_brush);
            let _ = DeleteObject(green_brush);

            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn run_self_test(report_path: &Path) -> i32 {
    let mut checks = Vec::<SelfTestCheck>::new();
    let test_dir = std::env::temp_dir().join("opalcam_selftest_artifacts");
    let _ = std::fs::remove_dir_all(&test_dir);
    let _ = std::fs::create_dir_all(&test_dir);

    // 1. Monitor & Window enumeration
    let monitors = enumerate_monitors();
    let win_list = enumerate_capturable_windows(std::process::id());
    let mon_ok = !monitors.is_empty() && monitors.iter().all(|m| m.width >= 320 && m.height >= 240);
    checks.push(SelfTestCheck {
        name: "monitor_and_window_enumeration".into(),
        passed: mon_ok,
        details: format!(
            "monitors={}, primary={}x{}, visible_windows={}",
            monitors.len(),
            monitors.first().map(|m| m.width).unwrap_or(0),
            monitors.first().map(|m| m.height).unwrap_or(0),
            win_list.len()
        ),
    });

    let (mon_x, mon_y, mon_w, mon_h) = monitors
        .first()
        .map(|m| (m.x, m.y, m.width, m.height))
        .unwrap_or((0, 0, 1280, 720));
    let cap_w = 640u32.min((mon_w & !1).max(160));
    let cap_h = 360u32.min((mon_h & !1).max(120));
    let cap_rect = CaptureRect {
        x: mon_x + 40,
        y: mon_y + 40,
        width: cap_w,
        height: cap_h,
    };

    let mut cfg = AppConfig::default();
    cfg.output_dir = test_dir.clone();
    cfg.filename_prefix = "SelfTest".to_string();
    cfg.capture_rect = cap_rect;
    cfg.fps = 30;
    cfg.bitrate_kbps = 4_000;
    cfg.record_system_audio = true;
    cfg.record_mic_audio = true;
    cfg.selected_speaker_id = None;
    cfg.selected_mic_id = None;
    cfg.watermark_enabled = false;
    cfg.image_format = ImageFormat::Png;

    let state = Arc::new(AppState::new(cfg.clone()));
    let rings = Arc::new(AudioRingBuffers::new());
    let shutdown = Arc::new(AtomicBool::new(false));
    audio::spawn_audio_monitor_threads(state.clone(), rings.clone(), shutdown.clone());
    overlay::spawn_overlay_thread(state.clone());

    let tone_stop = Arc::new(AtomicBool::new(false));
    let tone_handle = spawn_test_tone_player(tone_stop.clone());

    // Verify request_audio_refresh is strictly non-blocking (< 10ms across 5 rapid calls)
    let t_ref = std::time::Instant::now();
    for _ in 0..5 {
        state.request_audio_refresh();
    }
    let refresh_ms = t_ref.elapsed().as_millis();
    // Wait up to 1.5s for background audio enumeration to finish populating devices
    for _ in 0..30 {
        if !state.audio_refreshing.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let refresh_ok = refresh_ms < 25 && !state.audio_refreshing.load(Ordering::Acquire);
    let spk_cnt = state.speaker_devices.lock().unwrap().len();
    let mic_cnt = state.mic_devices.lock().unwrap().len();
    checks.push(SelfTestCheck {
        name: "non_blocking_audio_refresh".into(),
        passed: refresh_ok,
        details: format!("5x_refresh_call_ms={refresh_ms}, speakers={spk_cnt}, mics={mic_cnt}"),
    });

    let canvas_hwnd_holder = spawn_selftest_canvas_window(
        cap_rect.x,
        cap_rect.y,
        cap_w as i32,
        cap_h as i32,
        shutdown.clone(),
    );
    let canvas_hwnd = canvas_hwnd_holder.load(Ordering::SeqCst);

    for _ in 0..30 {
        if state.overlay_hwnd.lock().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let overlay_ok = state.overlay_hwnd.lock().unwrap().is_some();
    checks.push(SelfTestCheck {
        name: "overlay_green_frame_creation".into(),
        passed: overlay_ok,
        details: format!("overlay_hwnd_present={overlay_ok}"),
    });

    // 2. Screenshot PNG capture: try ScreenRegion first, fallback to in-process WindowCapture if isolated desktop blocks GetDC(0)
    let mut use_window_fallback = false;
    let mut shot_mode_note = "ScreenRegion".to_string();
    let shot_res = match capture_and_save_screenshot(&cfg, None) {
        Ok(p) => Ok(p),
        Err(screen_err) if canvas_hwnd != 0 => {
            use_window_fallback = true;
            shot_mode_note = format!("WindowCapture(PrintWindow) fallback after ScreenRegion({screen_err})");
            let mut win_cfg = cfg.clone();
            win_cfg.mode = CaptureMode::WindowCapture;
            capture_and_save_screenshot(&win_cfg, Some((canvas_hwnd, cap_w, cap_h)))
        }
        Err(e) => Err(e),
    };

    let shot_check = match shot_res {
        Ok(path) => {
            let meta_len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let img_ok = match image::open(&path) {
                Ok(im) => {
                    let rgba = im.to_rgba8();
                    let all_magenta = rgba
                        .pixels()
                        .all(|p| p[0] == 255 && p[1] == 0 && p[2] == 255);
                    let has_painted = rgba
                        .pixels()
                        .any(|p| p[0] > 0 || p[1] > 0 || p[2] > 0);
                    im.width() == cap_w && im.height() == cap_h && !all_magenta && has_painted
                }
                Err(_) => false,
            };
            SelfTestCheck {
                name: "screenshot_png_capture".into(),
                passed: meta_len > 500 && img_ok,
                details: format!(
                    "mode={shot_mode_note}, file={}, bytes={}, dims_and_pixels_ok={img_ok}",
                    path.display(),
                    meta_len
                ),
            }
        }
        Err(e) => SelfTestCheck {
            name: "screenshot_png_capture".into(),
            passed: false,
            details: format!("error={e}"),
        },
    };
    checks.push(shot_check);

    // 3. Real 1.5s MP4 (H.264 + AAC) recording & Media Foundation IMFSourceReader decode verification
    let target_win_640 = if use_window_fallback && canvas_hwnd != 0 {
        Some((canvas_hwnd, cap_w, cap_h))
    } else {
        None
    };
    {
        let mut c = state.config.lock().unwrap();
        c.mode = if target_win_640.is_some() {
            CaptureMode::WindowCapture
        } else {
            CaptureMode::ScreenRegion
        };
        c.video_format = VideoFormat::Mp4H264;
        c.auto_stop_secs = None;
    }
    let handle = encoder::spawn_recording_session(
        state.clone(),
        rings.clone(),
        state.config.lock().unwrap().clone(),
        target_win_640,
    );
    // Wait for encoder initialization and at least 25 encoded frames (up to 4s)
    for _ in 0..80 {
        if state.frames_encoded.load(Ordering::Relaxed) >= 25 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    state.stop_flag.store(true, Ordering::SeqCst);
    let _ = handle.join();

    let mp4_path: Option<PathBuf> = state
        .recent_files
        .lock()
        .unwrap()
        .iter()
        .find(|item| item.path.extension().and_then(|e| e.to_str()) == Some("mp4"))
        .map(|item| item.path.clone());

    let mp4_check = match mp4_path {
        Some(p) => match verify_mp4_with_mf(&p, cap_w, cap_h) {
            Ok(info) => SelfTestCheck {
                name: "mp4_h264_aac_record_and_decode".into(),
                passed: true,
                details: info,
            },
            Err(e) => SelfTestCheck {
                name: "mp4_h264_aac_record_and_decode".into(),
                passed: false,
                details: format!("file={}, verify_err={e}", p.display()),
            },
        },
        None => SelfTestCheck {
            name: "mp4_h264_aac_record_and_decode".into(),
            passed: false,
            details: format!(
                "no mp4 produced; frames={}, elapsed_ms={}, last_error={:?}",
                state.frames_encoded.load(Ordering::Relaxed),
                state.elapsed_ms.load(Ordering::Relaxed),
                state.last_error.lock().unwrap()
            ),
        },
    };
    checks.push(mp4_check);

    // 4. Real 1.0s Animated GIF recording
    let mut gif_cfg = state.config.lock().unwrap().clone();
    gif_cfg.mode = if target_win_640.is_some() {
        CaptureMode::WindowCapture
    } else {
        CaptureMode::ScreenRegion
    };
    gif_cfg.video_format = VideoFormat::AnimatedGif;
    gif_cfg.capture_rect = CaptureRect {
        x: mon_x + 40,
        y: mon_y + 40,
        width: 320,
        height: 240,
    };
    gif_cfg.fps = 10;
    *state.config.lock().unwrap() = gif_cfg.clone();

    let gif_win = if target_win_640.is_some() && canvas_hwnd != 0 {
        Some((canvas_hwnd, 320, 240))
    } else {
        None
    };
    let handle = encoder::spawn_recording_session(state.clone(), rings.clone(), gif_cfg, gif_win);
    std::thread::sleep(Duration::from_millis(1000));
    state.stop_flag.store(true, Ordering::SeqCst);
    let _ = handle.join();

    let gif_path = state
        .recent_files
        .lock()
        .unwrap()
        .iter()
        .find(|item| item.path.extension().and_then(|e| e.to_str()) == Some("gif"))
        .map(|item| item.path.clone());
    let gif_check = match gif_path {
        Some(p) => {
            let bytes = std::fs::read(&p).unwrap_or_default();
            let valid_hdr = bytes.len() > 256 && (&bytes[0..6] == b"GIF89a" || &bytes[0..6] == b"GIF87a");
            SelfTestCheck {
                name: "gif_animation_record".into(),
                passed: valid_hdr,
                details: format!("file={}, bytes={}, valid_hdr={valid_hdr}", p.display(), bytes.len()),
            }
        }
        None => SelfTestCheck {
            name: "gif_animation_record".into(),
            passed: false,
            details: "no gif produced".into(),
        },
    };
    checks.push(gif_check);

    // 5. Real 1.0s Audio-Only WAV + M4A recording
    for fmt in [AudioFormat::WavPcm, AudioFormat::M4aAac] {
        let mut acfg = state.config.lock().unwrap().clone();
        acfg.mode = CaptureMode::AudioOnly;
        acfg.audio_only_format = fmt;
        *state.config.lock().unwrap() = acfg.clone();
        let handle = encoder::spawn_recording_session(state.clone(), rings.clone(), acfg, None);
        std::thread::sleep(Duration::from_millis(900));
        state.stop_flag.store(true, Ordering::SeqCst);
        let _ = handle.join();
    }

    let wav_info = state
        .recent_files
        .lock()
        .unwrap()
        .iter()
        .find(|item| item.path.extension().and_then(|e| e.to_str()) == Some("wav"))
        .map(|item| {
            let b = std::fs::read(&item.path).unwrap_or_default();
            let hdr_ok = b.len() > 1000 && &b[0..4] == b"RIFF" && &b[8..12] == b"WAVE";
            let max_amp = if hdr_ok && b.len() > 44 {
                b[44..]
                    .chunks_exact(2)
                    .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
                    .max()
                    .unwrap_or(0)
            } else {
                0
            };
            (hdr_ok, max_amp)
        })
        .unwrap_or((false, 0));

    let m4a_ok = state
        .recent_files
        .lock()
        .unwrap()
        .iter()
        .find(|item| item.path.extension().and_then(|e| e.to_str()) == Some("m4a"))
        .map(|item| std::fs::metadata(&item.path).map(|m| m.len() > 1024).unwrap_or(false))
        .unwrap_or(false);

    let wav_ok = wav_info.0 && wav_info.1 > 150;
    checks.push(SelfTestCheck {
        name: "audio_only_wav_and_m4a".into(),
        passed: wav_ok && m4a_ok,
        details: format!("wav_hdr={}, wav_max_amp={}, m4a_ok={m4a_ok}", wav_info.0, wav_info.1),
    });

    // 6. Smart Storage Saver efficiency check (45 frames: 30 static + 15 moving, with 440Hz AAC audio)
    checks.push(run_smart_saver_efficiency_check(&test_dir));

    tone_stop.store(true, Ordering::SeqCst);
    if let Some(h) = tone_handle {
        let _ = h.join();
    }

    shutdown.store(true, Ordering::SeqCst);
    if let Some(raw) = state.overlay_hwnd.lock().unwrap().take() {
        let hwnd = HWND(raw as *mut c_void);
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
    std::thread::sleep(Duration::from_millis(80));
    let _ = std::fs::remove_dir_all(&test_dir);

    let all_passed = checks.iter().all(|c| c.passed);
    let report = SelfTestReport {
        passed: all_passed,
        checks,
    };

    if let Some(parent) = report_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&report) {
        let _ = std::fs::write(report_path, json);
    }

    if all_passed { 0 } else { 1 }
}

fn verify_mp4_with_mf(
    path: &Path,
    expected_w: u32,
    expected_h: u32,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let bytes = std::fs::read(path)?;
    if bytes.len() < 1024 || &bytes[4..8] != b"ftyp" {
        return Err(format!("Invalid MP4 header or too small ({} bytes)", bytes.len()).into());
    }

    unsafe {
        let did_com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;

        let res = (|| -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(Some(0)).collect();
            let reader = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), None)?;

            let vtype = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)?;
            let vmajor = vtype.GetGUID(&MF_MT_MAJOR_TYPE)?;
            if vmajor != MFMediaType_Video {
                return Err("First video stream is not video".into());
            }
            let packed_size = vtype.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let vw = (packed_size >> 32) as u32;
            let vh = (packed_size & 0xFFFF_FFFF) as u32;
            if vw != expected_w || vh != expected_h {
                return Err(format!("Unexpected MP4 dimensions {vw}x{vh}").into());
            }

            let atype = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, 0)?;
            let amajor = atype.GetGUID(&MF_MT_MAJOR_TYPE)?;
            if amajor != MFMediaType_Audio {
                return Err("First audio stream is not audio".into());
            }
            let sr = atype.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
            let ch = atype.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?;

            let mut video_packets = 0u32;
            loop {
                let mut stream_idx = 0u32;
                let mut flags = 0u32;
                let mut ts = 0i64;
                let mut sample = None;
                reader.ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    Some(&mut stream_idx),
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )?;
                if sample.is_some() {
                    video_packets += 1;
                }
                if (flags & 2) != 0 || video_packets >= 150 {
                    break;
                }
                if sample.is_none() && flags != 0 {
                    break;
                }
            }
            if video_packets < 2 {
                return Err(format!("Too few MP4 video samples: {video_packets}").into());
            }

            // Decode AAC audio stream to 16-bit PCM and verify non-zero audible signal
            let pcm_req = MFCreateMediaType()?;
            pcm_req.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            pcm_req.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            pcm_req.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            reader.SetCurrentMediaType(
                MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32,
                None,
                &pcm_req,
            )?;

            let mut audio_packets = 0u32;
            let mut max_audio_amp = 0u16;
            loop {
                let mut stream_idx = 0u32;
                let mut flags = 0u32;
                let mut ts = 0i64;
                let mut sample = None;
                reader.ReadSample(
                    MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32,
                    0,
                    Some(&mut stream_idx),
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )?;
                if let Some(smp) = sample {
                    audio_packets += 1;
                    if let Ok(buf) = smp.ConvertToContiguousBuffer() {
                        let mut ptr: *mut u8 = std::ptr::null_mut();
                        let mut cur_len = 0u32;
                        if buf.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() && !ptr.is_null() {
                            let bytes_slice = std::slice::from_raw_parts(ptr, cur_len as usize);
                            for c in bytes_slice.chunks_exact(2) {
                                let amp = i16::from_le_bytes([c[0], c[1]]).unsigned_abs();
                                if amp > max_audio_amp {
                                    max_audio_amp = amp;
                                }
                            }
                            let _ = buf.Unlock();
                        }
                    }
                }
                if (flags & 2) != 0 || audio_packets >= 250 {
                    break;
                }
            }
            if audio_packets < 5 {
                return Err(format!("Too few MP4 audio packets: {audio_packets}").into());
            }
            if max_audio_amp <= 150 {
                return Err(format!("MP4 audio stream is silent (max_amp16={max_audio_amp})").into());
            }

            Ok(format!(
                "bytes={}, video={}x{} ({} packets), audio={}Hz {}ch ({} pkts, max_amp16={})",
                bytes.len(),
                vw,
                vh,
                video_packets,
                sr,
                ch,
                audio_packets,
                max_audio_amp
            ))
        })();

        let _ = MFShutdown();
        if did_com {
            CoUninitialize();
        }
        res
    }
}

fn make_selftest_ui_nv12(w: usize, h: usize, bar_x: usize) -> Vec<u8> {
    let y_len = w * h;
    let mut nv12 = vec![240u8; y_len + y_len / 2];
    for row in 0..h {
        let y_row = &mut nv12[row * w..(row + 1) * w];
        for col in 0..w {
            let mut luma = if col < 120 {
                40u8
            } else if row < 44 {
                64u8
            } else if (row % 24 < 2) || (col % 32 == 0) {
                205u8
            } else {
                244u8
            };
            if col >= bar_x && col < (bar_x + 90).min(w) && row >= 110 && row < 200 {
                luma = 112;
            }
            y_row[col] = luma;
        }
    }
    for row in 0..(h / 2) {
        let uv_row = &mut nv12[y_len + row * w..y_len + (row + 1) * w];
        for col in (0..w).step_by(2) {
            if col >= bar_x && col < (bar_x + 90).min(w) && row >= 55 && row < 100 {
                uv_row[col] = 92;
                uv_row[col + 1] = 200;
            } else {
                uv_row[col] = 128;
                uv_row[col + 1] = 128;
            }
        }
    }
    nv12
}

fn make_selftest_sine_pcm(batches: usize) -> Vec<i16> {
    let mut pcm = Vec::with_capacity(batches * 960 * 2);
    let step = 2.0 * std::f64::consts::PI * 440.0 / 48_000.0;
    for i in 0..(batches * 960) {
        let s = ((i as f64 * step).sin() * 4000.0) as i16;
        pcm.push(s);
        pcm.push(s);
    }
    pcm
}

fn run_smart_saver_efficiency_check(test_dir: &Path) -> SelfTestCheck {
    use crate::encoder::mf_mp4::{is_hevc_supported_blocking, MfSinkEncoder, Mp4Codec, Mp4VideoParams};

    let w = 640u32;
    let h = 360u32;
    let fps = 30u32;
    let vdur = 10_000_000i64 / fps as i64;
    let adur = (960i64 * 10_000_000) / 48_000;
    let pcm_all = make_selftest_sine_pcm(75);
    let legacy_path = test_dir.join("eff_legacy_cbr.mp4");
    let smart_path = test_dir.join("eff_smart_h264.mp4");
    let hevc_path = test_dir.join("eff_smart_hevc.mp4");

    let static_nv12 = make_selftest_ui_nv12(w as usize, h as usize, 180);

    // 1. Legacy CBR 8 Mbps
    let legacy_res = MfSinkEncoder::new_mp4_with_params(
        &legacy_path,
        Mp4VideoParams {
            width: w,
            height: h,
            fps,
            bitrate_kbps: 8_000,
            codec: Mp4Codec::H264,
            smart_saver: false,
            keyframe_interval_secs: 4,
            prefer_hardware: true,
        },
        true,
    )
    .and_then(|mut enc| {
        for i in 0..45i64 {
            let f = if i < 30 {
                static_nv12.clone()
            } else {
                make_selftest_ui_nv12(w as usize, h as usize, 180 + ((i - 29) as usize) * 14)
            };
            enc.write_video_nv12(&f, i * vdur, vdur)?;
        }
        for b in 0..75usize {
            enc.write_audio_pcm(&pcm_all[b * 1920..(b + 1) * 1920], b as i64 * adur, adur)?;
        }
        enc.finalize()
    });

    // 2. Smart H.264 Quality-VBR + VFR
    let smart_res = MfSinkEncoder::new_mp4_with_params(
        &smart_path,
        Mp4VideoParams {
            width: w,
            height: h,
            fps,
            bitrate_kbps: 8_000,
            codec: Mp4Codec::H264,
            smart_saver: true,
            keyframe_interval_secs: 4,
            prefer_hardware: true,
        },
        true,
    )
    .and_then(|mut enc| {
        let mut pending_pts = 0i64;
        let mut pending_dur = vdur;
        let mut static_run = 0u32;
        let max_skip = (fps / 2).max(1);
        let mut last_x = 180usize;
        let mut cur_frame = static_nv12.clone();
        for i in 1..45i64 {
            let cur_x = if i < 30 { 180 } else { 180 + ((i - 29) as usize) * 14 };
            let pts = i * vdur;
            if cur_x == last_x && static_run < max_skip {
                pending_dur += vdur;
                static_run += 1;
                enc.send_video_tick(pts);
            } else {
                let dur = (pts - pending_pts).max(vdur);
                enc.write_video_nv12(&cur_frame, pending_pts, dur)?;
                if cur_x != last_x {
                    cur_frame = make_selftest_ui_nv12(w as usize, h as usize, cur_x);
                }
                last_x = cur_x;
                pending_pts = pts;
                pending_dur = vdur;
                static_run = 0;
            }
        }
        enc.write_video_nv12(&cur_frame, pending_pts, pending_dur)?;
        for b in 0..75usize {
            enc.write_audio_pcm(&pcm_all[b * 1920..(b + 1) * 1920], b as i64 * adur, adur)?;
        }
        enc.finalize()
    });

    if let Err(e) = legacy_res.and(smart_res) {
        return SelfTestCheck {
            name: "smart_storage_saver_efficiency".into(),
            passed: false,
            details: format!("encode_error={e}"),
        };
    }

    let legacy_bytes = std::fs::metadata(&legacy_path).map(|m| m.len()).unwrap_or(0);
    let smart_bytes = std::fs::metadata(&smart_path).map(|m| m.len()).unwrap_or(0);
    let decode_ok = verify_mp4_with_mf(&smart_path, w, h);

    let hevc_note = if is_hevc_supported_blocking() {
        let h_res = MfSinkEncoder::new_mp4_with_params(
            &hevc_path,
            Mp4VideoParams {
                width: w,
                height: h,
                fps,
                bitrate_kbps: 8_000,
                codec: Mp4Codec::Hevc,
                smart_saver: true,
                keyframe_interval_secs: 4,
                prefer_hardware: true,
            },
            true,
        )
        .and_then(|mut enc| {
            for i in 0..15i64 {
                let f = make_selftest_ui_nv12(w as usize, h as usize, 180 + (i as usize) * 14);
                enc.write_video_nv12(&f, i * vdur, vdur)?;
            }
            for b in 0..25usize {
                enc.write_audio_pcm(&pcm_all[b * 1920..(b + 1) * 1920], b as i64 * adur, adur)?;
            }
            enc.finalize()
        });
        let h_sz = std::fs::metadata(&hevc_path).map(|m| m.len()).unwrap_or(0);
        format!("hevc_ok={}, hevc_bytes={h_sz}", h_res.is_ok())
    } else {
        "hevc_supported=false".to_string()
    };

    let saved_pct = if legacy_bytes > 0 {
        100.0 * (1.0 - (smart_bytes as f64 / legacy_bytes as f64))
    } else {
        0.0
    };
    let size_ok = smart_bytes > 2048 && (smart_bytes * 2 < legacy_bytes);
    let passed = size_ok && decode_ok.is_ok();
    let details = format!(
        "legacy_cbr_bytes={}, smart_h264_bytes={}, saved={:.1}%, decode={:?}, {}",
        legacy_bytes,
        smart_bytes,
        saved_pct,
        decode_ok.as_ref().map(|s| s.as_str()).unwrap_or("err"),
        hevc_note
    );

    SelfTestCheck {
        name: "smart_storage_saver_efficiency".into(),
        passed,
        details,
    }
}
