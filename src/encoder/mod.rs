pub mod gif_enc;
pub mod mf_mp4;
pub mod screenshot;
pub mod wav_enc;

use crate::audio::{AudioRingBuffers, TARGET_SAMPLE_RATE};
use crate::capture::compositor::{bgra_to_nv12, FrameCompositor};
use crate::capture::ActiveCapturer;
use crate::config::{AppConfig, AudioFormat, CaptureMode, VideoFormat};
use crate::state::{AppState, RecordedItem, RecordingStatus};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn spawn_recording_session(
    state: Arc<AppState>,
    rings: Arc<AudioRingBuffers>,
    cfg_snapshot: AppConfig,
    target_window: Option<(isize, u32, u32)>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("opalcam-recorder".into())
        .spawn(move || {
            if let Err(e) = run_recording_pipeline(&state, &rings, &cfg_snapshot, target_window) {
                state.set_error(format!("Recording error: {e}"));
                state.set_toast(format!("Error: {e}"));
            }
            state.stop_flag.store(false, Ordering::SeqCst);
            state.paused_flag.store(false, Ordering::SeqCst);
            state.set_status(RecordingStatus::Idle);
            crate::overlay::notify_overlay_sync(&state);
        })
        .expect("Failed to spawn recorder thread")
}

fn run_recording_pipeline(
    state: &Arc<AppState>,
    rings: &Arc<AudioRingBuffers>,
    cfg: &AppConfig,
    target_window: Option<(isize, u32, u32)>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    cfg.ensure_output_dir()?;
    state.clear_error();
    state.stop_flag.store(false, Ordering::SeqCst);
    state.paused_flag.store(false, Ordering::SeqCst);
    state.elapsed_ms.store(0, Ordering::Relaxed);
    state.bytes_written.store(0, Ordering::Relaxed);
    state.frames_encoded.store(0, Ordering::Relaxed);
    state.actual_fps_x100.store(0, Ordering::Relaxed);

    // Optional countdown (0 or 3s)
    if cfg.countdown_secs > 0 {
        for sec in (1..=cfg.countdown_secs).rev() {
            if state.stop_flag.load(Ordering::SeqCst) {
                return Ok(());
            }
            state.set_status(RecordingStatus::Countdown(sec));
            crate::overlay::notify_overlay_sync(state);
            for _ in 0..10 {
                if state.stop_flag.load(Ordering::SeqCst) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    rings.clear();
    state.set_status(RecordingStatus::Recording);
    crate::overlay::notify_overlay_sync(state);

    let result = match cfg.mode {
        CaptureMode::AudioOnly => record_audio_only(state, rings, cfg),
        CaptureMode::ScreenRegion | CaptureMode::WindowCapture => {
            record_video_session(state, rings, cfg, target_window)
        }
    };

    state.set_status(RecordingStatus::Finalizing);
    crate::overlay::notify_overlay_sync(state);

    match result {
        Ok((out_path, kind)) => {
            let size = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            state.bytes_written.store(size, Ordering::Relaxed);
            state.push_recent(RecordedItem {
                path: out_path.clone(),
                kind,
                size_bytes: size,
                created_label: chrono::Local::now().format("%H:%M:%S").to_string(),
            });
            state.set_toast(format!(
                "Saved: {}",
                out_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
            ));
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn record_audio_only(
    state: &Arc<AppState>,
    rings: &Arc<AudioRingBuffers>,
    cfg: &AppConfig,
) -> Result<(PathBuf, String), Box<dyn std::error::Error + Send + Sync>> {
    let use_sys = cfg.record_system_audio || !cfg.record_mic_audio;
    let use_mic = cfg.record_mic_audio;

    let (ext, kind) = match cfg.audio_only_format {
        AudioFormat::M4aAac => ("m4a", "M4A Audio"),
        AudioFormat::WavPcm => ("wav", "WAV Audio"),
    };
    let out_path = cfg.next_output_path(ext);

    enum AudioSink {
        M4a(mf_mp4::MfSinkEncoder),
        Wav(wav_enc::WavWriter),
    }

    let mut sink = match cfg.audio_only_format {
        AudioFormat::M4aAac => AudioSink::M4a(mf_mp4::MfSinkEncoder::new_audio_only(&out_path)?),
        AudioFormat::WavPcm => AudioSink::Wav(wav_enc::WavWriter::create(&out_path, TARGET_SAMPLE_RATE, 2)?),
    };

    rings.clear();
    let mut active_elapsed = Duration::ZERO;
    let mut last_tick = Instant::now();
    let mut audio_frames_emitted: u64 = 0;
    let mut pcm_i16 = Vec::<i16>::with_capacity(2048);
    let _ = (use_sys, use_mic);

    while !state.stop_flag.load(Ordering::SeqCst) {
        let now = Instant::now();
        let dt = now.duration_since(last_tick);
        last_tick = now;

        if state.paused_flag.load(Ordering::SeqCst) {
            state.set_status(RecordingStatus::Paused);
            rings.clear();
            std::thread::sleep(Duration::from_millis(25));
            continue;
        }
        state.set_status(RecordingStatus::Recording);
        active_elapsed += dt;
        state
            .elapsed_ms
            .store(active_elapsed.as_millis() as u64, Ordering::Relaxed);

        if let Some(limit) = cfg.auto_stop_secs {
            if active_elapsed.as_secs() >= limit {
                break;
            }
        }

        const AUDIO_BATCH: u64 = 960;
        let target_frames = (active_elapsed.as_secs_f64() * TARGET_SAMPLE_RATE as f64) as u64;
        while target_frames.saturating_sub(audio_frames_emitted) >= AUDIO_BATCH {
            let (live_sys, live_sys_vol, live_mic, live_mic_vol) = {
                let c = state.config.lock().unwrap();
                let mut s = c.record_system_audio;
                let mut m = c.record_mic_audio;
                if !s && !m {
                    s = true;
                    m = true;
                }
                (s, c.system_volume, m, c.mic_volume)
            };
            rings.drain_mixed_i16(
                AUDIO_BATCH as usize,
                live_sys,
                live_sys_vol,
                live_mic,
                live_mic_vol,
                &mut pcm_i16,
            );
            let time_100ns = ((audio_frames_emitted as i128 * 10_000_000)
                / TARGET_SAMPLE_RATE as i128) as i64;
            let dur_100ns =
                ((AUDIO_BATCH as i128 * 10_000_000) / TARGET_SAMPLE_RATE as i128) as i64;
            match &mut sink {
                AudioSink::M4a(enc) => enc.write_audio_pcm(&pcm_i16, time_100ns, dur_100ns)?,
                AudioSink::Wav(wav) => wav.write_samples(&pcm_i16)?,
            }
            audio_frames_emitted += AUDIO_BATCH;
            if let Ok(meta) = std::fs::metadata(&out_path) {
                state.bytes_written.store(meta.len(), Ordering::Relaxed);
            }
        }

        std::thread::sleep(Duration::from_millis(12));
    }

    // Flush any tail frames so audio-only output is never truncated
    let target_frames = (active_elapsed.as_secs_f64() * TARGET_SAMPLE_RATE as f64) as u64;
    let rem = target_frames.saturating_sub(audio_frames_emitted).min(4800) as usize;
    if rem > 0 {
        let (live_sys, live_sys_vol, live_mic, live_mic_vol) = {
            let c = state.config.lock().unwrap();
            let mut s = c.record_system_audio;
            let mut m = c.record_mic_audio;
            if !s && !m {
                s = true;
                m = true;
            }
            (s, c.system_volume, m, c.mic_volume)
        };
        rings.drain_mixed_i16(rem, live_sys, live_sys_vol, live_mic, live_mic_vol, &mut pcm_i16);
        let time_100ns = ((audio_frames_emitted as i128 * 10_000_000)
            / TARGET_SAMPLE_RATE as i128) as i64;
        let dur_100ns = ((rem as i128 * 10_000_000) / TARGET_SAMPLE_RATE as i128) as i64;
        match &mut sink {
            AudioSink::M4a(enc) => enc.write_audio_pcm(&pcm_i16, time_100ns, dur_100ns)?,
            AudioSink::Wav(wav) => wav.write_samples(&pcm_i16)?,
        }
    }

    match sink {
        AudioSink::M4a(enc) => enc.finalize()?,
        AudioSink::Wav(wav) => wav.finalize()?,
    }

    Ok((out_path, kind.to_string()))
}

fn record_video_session(
    state: &Arc<AppState>,
    rings: &Arc<AudioRingBuffers>,
    cfg: &AppConfig,
    target_window: Option<(isize, u32, u32)>,
) -> Result<(PathBuf, String), Box<dyn std::error::Error + Send + Sync>> {
    let rect = cfg.capture_rect.aligned(cfg.resolution_alignment);
    let (mut capturer, width, height, origin_x, origin_y) = match cfg.mode {
        CaptureMode::ScreenRegion => (
            ActiveCapturer::new_screen_region(rect),
            rect.width,
            rect.height,
            rect.x,
            rect.y,
        ),
        CaptureMode::WindowCapture => {
            let (hwnd, w, h) = target_window.ok_or("No target window selected")?;
            let w = (w.max(160)) & !1;
            let h = (h.max(120)) & !1;
            (ActiveCapturer::new_window(hwnd, w, h), w, h, 0, 0)
        }
        CaptureMode::AudioOnly => unreachable!(),
    };

    let fps = cfg.fps.clamp(5, 60);
    // Always create AAC audio track for MP4 so toggling System Sound / Mic mid-recording works seamlessly
    let enable_audio = cfg.video_format.is_mp4();

    let (ext, mut kind) = match cfg.video_format {
        VideoFormat::Mp4H264 => ("mp4", "MP4 Video (H.264)"),
        VideoFormat::Mp4Hevc => ("mp4", "MP4 Video (HEVC)"),
        VideoFormat::AnimatedGif => ("gif", "GIF Animation"),
    };
    let out_path = cfg.next_output_path(ext);

    enum VideoSink {
        Mp4(mf_mp4::MfSinkEncoder),
        Gif(gif_enc::GifRecorder),
    }

    let effective_fps = if cfg.video_format == VideoFormat::AnimatedGif {
        cfg.gif_fps.clamp(1, 15)
    } else {
        fps
    };

    let mut sink = match cfg.video_format {
        VideoFormat::Mp4H264 => VideoSink::Mp4(mf_mp4::MfSinkEncoder::new_mp4_with_params(
            &out_path,
            mf_mp4::Mp4VideoParams {
                width,
                height,
                fps: effective_fps,
                bitrate_kbps: cfg.bitrate_kbps,
                codec: mf_mp4::Mp4Codec::H264,
                smart_saver: cfg.smart_storage_saver,
                keyframe_interval_secs: cfg.keyframe_interval_secs.clamp(1, 10),
                prefer_hardware: cfg.prefer_hardware_encoder,
            },
            enable_audio,
        )?),
        VideoFormat::Mp4Hevc => {
            let hevc_res = mf_mp4::MfSinkEncoder::new_mp4_with_params(
                &out_path,
                mf_mp4::Mp4VideoParams {
                    width,
                    height,
                    fps: effective_fps,
                    bitrate_kbps: cfg.bitrate_kbps,
                    codec: mf_mp4::Mp4Codec::Hevc,
                    smart_saver: cfg.smart_storage_saver,
                    keyframe_interval_secs: cfg.keyframe_interval_secs.clamp(1, 10),
                    prefer_hardware: cfg.prefer_hardware_encoder,
                },
                enable_audio,
            );
            match hevc_res {
                Ok(enc) => VideoSink::Mp4(enc),
                Err(_) => {
                    kind = "MP4 Video (H.264)";
                    state.set_toast("HEVC unavailable; recording in H.264 Smart VBR");
                    VideoSink::Mp4(mf_mp4::MfSinkEncoder::new_mp4_with_params(
                        &out_path,
                        mf_mp4::Mp4VideoParams {
                            width,
                            height,
                            fps: effective_fps,
                            bitrate_kbps: cfg.bitrate_kbps,
                            codec: mf_mp4::Mp4Codec::H264,
                            smart_saver: cfg.smart_storage_saver,
                            keyframe_interval_secs: cfg.keyframe_interval_secs.clamp(1, 10),
                            prefer_hardware: cfg.prefer_hardware_encoder,
                        },
                        enable_audio,
                    )?)
                }
            }
        }
        VideoFormat::AnimatedGif => VideoSink::Gif(gif_enc::GifRecorder::create(
            &out_path,
            width as u16,
            height as u16,
            effective_fps,
            cfg.gif_loop_infinite,
        )?),
    };

    let mut compositor = FrameCompositor::new(cfg);
    let mut live_cfg = cfg.clone();
    let mut bgra = Vec::<u8>::with_capacity((width as usize) * (height as usize) * 4);
    let mut last_encoded_bgra = Vec::<u8>::with_capacity((width as usize) * (height as usize) * 4);
    let mut pending_nv12 = vec![0u8; (width as usize) * (height as usize) * 3 / 2];
    let mut has_pending_video = false;
    let mut pending_pts_100ns = 0i64;
    let mut pending_dur_100ns = 0i64;
    let mut static_skip_run = 0u32;
    let max_static_skip = (effective_fps / 2).max(1);
    let mut pcm_i16 = Vec::<i16>::with_capacity(2048);

    let frame_dur = Duration::from_secs_f64(1.0 / effective_fps as f64);
    let frame_dur_100ns = (10_000_000i64) / (effective_fps as i64);

    let mut active_elapsed = Duration::ZERO;
    rings.clear();
    let mut last_tick = Instant::now();
    let mut frame_index: u64 = 0;
    let mut audio_frames_emitted: u64 = 0;
    let mut fps_window_start = Instant::now();
    let mut fps_window_frames: u64 = 0;
    let mut current_fps: f32 = effective_fps as f32;

    while !state.stop_flag.load(Ordering::SeqCst) {
        let now = Instant::now();
        let dt = now.duration_since(last_tick);
        last_tick = now;

        if state.paused_flag.load(Ordering::SeqCst) {
            if state.status() != RecordingStatus::Paused {
                state.set_status(RecordingStatus::Paused);
                crate::overlay::notify_overlay_sync(state);
            }
            if state.screenshot_requested.swap(false, Ordering::SeqCst) {
                let frame_bgra = if !last_encoded_bgra.is_empty() {
                    &last_encoded_bgra
                } else {
                    &bgra
                };
                if !frame_bgra.is_empty() {
                    {
                        let c = state.config.lock().unwrap();
                        sync_live_overlay_config(&mut live_cfg, &c, true);
                    }
                    save_mid_recording_screenshot(state, frame_bgra, width, height, &live_cfg);
                }
            }
            rings.clear();
            std::thread::sleep(Duration::from_millis(25));
            continue;
        }
        if state.status() != RecordingStatus::Recording {
            state.set_status(RecordingStatus::Recording);
            crate::overlay::notify_overlay_sync(state);
        }

        active_elapsed += dt;
        state
            .elapsed_ms
            .store(active_elapsed.as_millis() as u64, Ordering::Relaxed);

        if let Some(limit) = cfg.auto_stop_secs {
            if active_elapsed.as_secs() >= limit {
                break;
            }
        }

        // 1. Pump audio aligned to active_elapsed in clean 20ms (960-frame) batches using live config
        if enable_audio {
            const AUDIO_BATCH: u64 = 960;
            let target_audio = (active_elapsed.as_secs_f64() * TARGET_SAMPLE_RATE as f64) as u64;
            while target_audio.saturating_sub(audio_frames_emitted) >= AUDIO_BATCH {
                let (live_sys, live_sys_vol, live_mic, live_mic_vol) = {
                    let c = state.config.lock().unwrap();
                    (
                        c.record_system_audio,
                        c.system_volume,
                        c.record_mic_audio,
                        c.mic_volume,
                    )
                };
                rings.drain_mixed_i16(
                    AUDIO_BATCH as usize,
                    live_sys,
                    live_sys_vol,
                    live_mic,
                    live_mic_vol,
                    &mut pcm_i16,
                );
                let time_100ns = ((audio_frames_emitted as i128 * 10_000_000)
                    / TARGET_SAMPLE_RATE as i128) as i64;
                let dur_100ns =
                    ((AUDIO_BATCH as i128 * 10_000_000) / TARGET_SAMPLE_RATE as i128) as i64;
                if let VideoSink::Mp4(enc) = &mut sink {
                    enc.write_audio_pcm(&pcm_i16, time_100ns, dur_100ns)?;
                }
                audio_frames_emitted += AUDIO_BATCH;
            }
        }

        // 2. Capture & encode video frame on CFR schedule
        let expected_frame_time = frame_dur.mul_f64(frame_index as f64);
        if active_elapsed >= expected_frame_time {
            capturer.capture_into(&mut bgra)?;

            // Refresh only live overlay/encoder flags to avoid per-frame String/PathBuf clones
            let screenshot_due = state.screenshot_requested.swap(false, Ordering::SeqCst);
            {
                let c = state.config.lock().unwrap();
                sync_live_overlay_config(&mut live_cfg, &c, screenshot_due);
            }
            compositor.apply(
                &mut bgra,
                width,
                height,
                origin_x,
                origin_y,
                &live_cfg,
                current_fps,
            );

            // Handle mid-recording screenshot request seamlessly (oCam F3)
            if screenshot_due {
                save_mid_recording_screenshot(state, &bgra, width, height, &live_cfg);
            }

            let pts_100ns = (frame_index as i64) * frame_dur_100ns;
            match &mut sink {
                VideoSink::Mp4(enc) => {
                    if !has_pending_video {
                        bgra_to_nv12(&bgra, width as usize, height as usize, &mut pending_nv12);
                        std::mem::swap(&mut bgra, &mut last_encoded_bgra);
                        pending_pts_100ns = pts_100ns;
                        pending_dur_100ns = frame_dur_100ns;
                        static_skip_run = 0;
                        has_pending_video = true;
                    } else if live_cfg.smart_storage_saver
                        && !live_cfg.show_fps_overlay
                        && bgra == last_encoded_bgra
                        && static_skip_run < max_static_skip
                    {
                        pending_dur_100ns += frame_dur_100ns;
                        static_skip_run += 1;
                        enc.send_video_tick(pts_100ns);
                    } else {
                        let actual_dur = (pts_100ns - pending_pts_100ns).max(frame_dur_100ns);
                        enc.write_video_nv12(&pending_nv12, pending_pts_100ns, actual_dur)?;
                        bgra_to_nv12(&bgra, width as usize, height as usize, &mut pending_nv12);
                        std::mem::swap(&mut bgra, &mut last_encoded_bgra);
                        pending_pts_100ns = pts_100ns;
                        pending_dur_100ns = frame_dur_100ns;
                        static_skip_run = 0;
                    }
                }
                VideoSink::Gif(gif) => {
                    gif.write_bgra_frame(&bgra)?;
                }
            }

            frame_index += 1;
            fps_window_frames += 1;
            state.frames_encoded.store(frame_index, Ordering::Relaxed);

            let win_dt = fps_window_start.elapsed().as_secs_f32();
            if win_dt >= 0.5 {
                current_fps = fps_window_frames as f32 / win_dt;
                state
                    .actual_fps_x100
                    .store((current_fps * 100.0) as u32, Ordering::Relaxed);
                fps_window_frames = 0;
                fps_window_start = Instant::now();
                if let Ok(meta) = std::fs::metadata(&out_path) {
                    state.bytes_written.store(meta.len(), Ordering::Relaxed);
                }
            }
        } else {
            let wait = expected_frame_time.saturating_sub(active_elapsed);
            std::thread::sleep(wait.min(Duration::from_millis(4)));
        }
    }

    // Flush final pending video frame (Smart VFR) or ensure at least 1 frame was written
    if has_pending_video {
        if let VideoSink::Mp4(enc) = &mut sink {
            enc.write_video_nv12(&pending_nv12, pending_pts_100ns, pending_dur_100ns)?;
        }
    } else if frame_index == 0 {
        capturer.capture_into(&mut bgra)?;
        match &mut sink {
            VideoSink::Mp4(enc) => {
                bgra_to_nv12(&bgra, width as usize, height as usize, &mut pending_nv12);
                enc.write_video_nv12(&pending_nv12, 0, frame_dur_100ns)?;
            }
            VideoSink::Gif(gif) => {
                gif.write_bgra_frame(&bgra)?;
            }
        }
        frame_index = 1;
    }
    if enable_audio {
        let target_audio = (active_elapsed.as_secs_f64() * TARGET_SAMPLE_RATE as f64) as u64;
        let rem = target_audio.saturating_sub(audio_frames_emitted).min(4800) as usize;
        if rem > 0 {
            let (live_sys, live_sys_vol, live_mic, live_mic_vol) = {
                let c = state.config.lock().unwrap();
                (
                    c.record_system_audio,
                    c.system_volume,
                    c.record_mic_audio,
                    c.mic_volume,
                )
            };
            rings.drain_mixed_i16(rem, live_sys, live_sys_vol, live_mic, live_mic_vol, &mut pcm_i16);
            let time_100ns = ((audio_frames_emitted as i128 * 10_000_000)
                / TARGET_SAMPLE_RATE as i128) as i64;
            let dur_100ns = ((rem as i128 * 10_000_000) / TARGET_SAMPLE_RATE as i128) as i64;
            if let VideoSink::Mp4(enc) = &mut sink {
                enc.write_audio_pcm(&pcm_i16, time_100ns, dur_100ns)?;
            }
            audio_frames_emitted += rem as u64;
        }
        if audio_frames_emitted == 0 {
            pcm_i16.resize(960 * 2, 0);
            if let VideoSink::Mp4(enc) = &mut sink {
                enc.write_audio_pcm(&pcm_i16, 0, 200_000)?;
            }
            audio_frames_emitted = 960;
        }
    }

    match sink {
        VideoSink::Mp4(enc) => enc.finalize().map_err(|e| {
            format!("finalize failed after frame_index={frame_index}, audio_frames={audio_frames_emitted}: {e}")
        })?,
        VideoSink::Gif(gif) => gif.finalize()?,
    }

    Ok((out_path, kind.to_string()))
}

fn sync_live_overlay_config(dst: &mut AppConfig, src: &AppConfig, include_shot_fields: bool) {
    dst.smart_storage_saver = src.smart_storage_saver;
    dst.capture_cursor = src.capture_cursor;
    dst.cursor_highlight = src.cursor_highlight;
    dst.cursor_highlight_color = src.cursor_highlight_color;
    dst.cursor_highlight_radius = src.cursor_highlight_radius;
    dst.click_effects = src.click_effects;
    dst.left_click_color = src.left_click_color;
    dst.right_click_color = src.right_click_color;
    dst.watermark_enabled = src.watermark_enabled;
    dst.watermark_pos = src.watermark_pos;
    dst.watermark_opacity = src.watermark_opacity;
    dst.show_fps_overlay = src.show_fps_overlay;
    if src.watermark_enabled && dst.watermark_text != src.watermark_text {
        dst.watermark_text.clone_from(&src.watermark_text);
    }
    if include_shot_fields {
        dst.image_format = src.image_format;
        dst.screenshot_include_cursor = src.screenshot_include_cursor;
        dst.jpeg_quality = src.jpeg_quality;
        dst.filename_template = src.filename_template;
        dst.file_start_number = src.file_start_number;
        if dst.output_dir != src.output_dir {
            dst.output_dir = src.output_dir.clone();
        }
        if dst.filename_prefix != src.filename_prefix {
            dst.filename_prefix.clone_from(&src.filename_prefix);
        }
    }
}

fn save_mid_recording_screenshot(
    state: &Arc<AppState>,
    bgra: &[u8],
    width: u32,
    height: u32,
    cfg: &AppConfig,
) {
    if let Ok(shot_path) = screenshot::save_bgra_screenshot(bgra, width, height, cfg) {
        let size = std::fs::metadata(&shot_path).map(|m| m.len()).unwrap_or(0);
        state.push_recent(RecordedItem {
            path: shot_path.clone(),
            kind: "Screenshot".to_string(),
            size_bytes: size,
            created_label: chrono::Local::now().format("%H:%M:%S").to_string(),
        });
        state.set_toast(format!(
            "Screenshot: {}",
            shot_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("image")
        ));
    }
}
