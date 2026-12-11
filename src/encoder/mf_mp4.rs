use crate::audio::{TARGET_CHANNELS, TARGET_SAMPLE_RATE};
use std::error::Error;
use std::path::Path;
use std::sync::OnceLock;
use windows::core::{GUID, Interface, PCWSTR, VARIANT};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_PeakConstrainedVBR, eAVEncCommonRateControlMode_Quality,
    eAVEncH264VProfile_High, eAVEncH265VProfile_Main_420_8, ICodecAPI, IMFAttributes,
    IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFCreateSinkWriterFromURL, MFMediaType_Audio, MFMediaType_Video, MFShutdown,
    MFStartup, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonQuality,
    CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVGOPSize, MFSTARTUP_NOSOCKET, MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
    MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mp4Codec {
    H264,
    Hevc,
}

#[derive(Debug, Clone, Copy)]
pub struct Mp4VideoParams {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: Mp4Codec,
    pub smart_saver: bool,
    pub keyframe_interval_secs: u32,
    pub prefer_hardware: bool,
}

static HEVC_SUPPORTED: OnceLock<bool> = OnceLock::new();

pub fn hevc_support_cached() -> Option<bool> {
    HEVC_SUPPORTED.get().copied()
}

pub fn is_hevc_supported_blocking() -> bool {
    *HEVC_SUPPORTED.get_or_init(|| {
        let probe_path = std::env::temp_dir()
            .join(format!("opalcam_hevc_probe_{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&probe_path);
        let ok = match MfSinkEncoder::new_mp4_with_params(
            &probe_path,
            Mp4VideoParams {
                width: 320,
                height: 240,
                fps: 30,
                bitrate_kbps: 5_000,
                codec: Mp4Codec::Hevc,
                smart_saver: true,
                keyframe_interval_secs: 4,
                prefer_hardware: true,
            },
            false,
        ) {
            Ok(mut enc) => {
                let nv12 = vec![128u8; 320 * 240 * 3 / 2];
                enc.write_video_nv12(&nv12, 0, 333_333).is_ok() && enc.finalize().is_ok()
            }
            Err(_) => false,
        };
        let _ = std::fs::remove_file(&probe_path);
        ok
    })
}

pub fn spawn_hevc_capability_probe() {
    if HEVC_SUPPORTED.get().is_some() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("opalcam-hevc-probe".into())
        .spawn(|| {
            let _ = is_hevc_supported_blocking();
        });
}

pub fn quality_level_for_preset(bitrate_kbps: u32, codec: Mp4Codec) -> u32 {
    match (bitrate_kbps, codec) {
        (0..=3_000, Mp4Codec::H264) => 62,
        (0..=3_000, Mp4Codec::Hevc) => 60,
        (3_001..=6_000, Mp4Codec::H264) => 72,
        (3_001..=6_000, Mp4Codec::Hevc) => 70,
        (6_001..=12_000, Mp4Codec::H264) => 80,
        (6_001..=12_000, Mp4Codec::Hevc) => 78,
        (_, Mp4Codec::H264) => 90,
        (_, Mp4Codec::Hevc) => 88,
    }
}

pub fn compute_effective_bitrate_bps(params: &Mp4VideoParams) -> (u32, u32) {
    if !params.smart_saver {
        let bps = params.bitrate_kbps.saturating_mul(1000).max(500_000);
        return (bps, bps);
    }
    let area_scale = ((params.width as f64 * params.height as f64) / (1920.0 * 1080.0))
        .clamp(0.15, 4.0)
        .powf(0.80);
    let fps_scale = ((params.fps as f64) / 30.0).clamp(0.4, 2.0).powf(0.65);
    let codec_factor = match params.codec {
        Mp4Codec::H264 => 0.45,
        Mp4Codec::Hevc => 0.28,
    };
    let avg_bps = ((params.bitrate_kbps as f64 * 1000.0) * area_scale * fps_scale * codec_factor)
        .round()
        .clamp(350_000.0, 50_000_000.0) as u32;
    let max_bps = ((params.bitrate_kbps as f64 * 1000.0) * area_scale.max(0.5) * fps_scale)
        .round()
        .clamp(avg_bps.max(1_500_000) as f64, 80_000_000.0) as u32;
    (avg_bps, max_bps)
}

pub struct MfSinkEncoder {
    writer: Option<IMFSinkWriter>,
    video_stream: Option<u32>,
    audio_stream: Option<u32>,
    did_com_init: bool,
    finalized: bool,
}

impl MfSinkEncoder {
    pub fn new_mp4_with_params(
        out_path: &Path,
        params: Mp4VideoParams,
        with_audio: bool,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        Self::create_internal(out_path, Some(params), with_audio)
    }

    pub fn new_audio_only(out_path: &Path) -> Result<Self, Box<dyn Error + Send + Sync>> {
        Self::create_internal(out_path, None, true)
    }

    fn create_internal(
        out_path: &Path,
        video: Option<Mp4VideoParams>,
        with_audio: bool,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        unsafe {
            let did_com_init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
                if did_com_init {
                    CoUninitialize();
                }
                return Err(e.into());
            }

            let use_hw = video.map(|v| v.prefer_hardware).unwrap_or(true);
            let attempts: &[(bool, bool)] = if use_hw {
                &[(true, true), (false, true), (true, false), (false, false)]
            } else {
                &[(false, true), (false, false)]
            };
            let mut last_err: Option<Box<dyn Error + Send + Sync>> = None;
            for &(enable_hw, use_profile) in attempts {
                match Self::init_writer(out_path, video, with_audio, enable_hw, use_profile, did_com_init) {
                    Ok(enc) => return Ok(enc),
                    Err(e) => last_err = Some(e),
                }
            }

            let _ = MFShutdown();
            if did_com_init {
                CoUninitialize();
            }
            Err(last_err.unwrap_or_else(|| "Failed to initialize Media Foundation writer".into()))
        }
    }

    unsafe fn init_writer(
        out_path: &Path,
        video: Option<Mp4VideoParams>,
        with_audio: bool,
        enable_hw: bool,
        use_profile: bool,
        did_com_init: bool,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let mut attrs: Option<IMFAttributes> = None;
        if enable_hw {
            MFCreateAttributes(&mut attrs, 1)?;
            if let Some(a) = &attrs {
                let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            }
        }

        let wide_path: Vec<u16> = out_path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let writer: IMFSinkWriter =
            MFCreateSinkWriterFromURL(PCWSTR(wide_path.as_ptr()), None, attrs.as_ref())?;

        let mut video_stream = None;
        if let Some(params) = video {
            let width = (params.width.max(160)) & !1;
            let height = (params.height.max(120)) & !1;
            let fps = params.fps.clamp(5, 60);
            let frame_size = ((width as u64) << 32) | (height as u64);
            let frame_rate = ((fps as u64) << 32) | 1u64;
            let par = (1u64 << 32) | 1u64;

            let (avg_bps, max_bps) = compute_effective_bitrate_bps(&params);
            let subtype = match params.codec {
                Mp4Codec::H264 => &MFVideoFormat_H264,
                Mp4Codec::Hevc => &MFVideoFormat_HEVC,
            };

            let mt_out: IMFMediaType = MFCreateMediaType()?;
            mt_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            mt_out.SetGUID(&MF_MT_SUBTYPE, subtype)?;
            mt_out.SetUINT32(&MF_MT_AVG_BITRATE, avg_bps)?;
            mt_out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mt_out.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
            mt_out.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
            mt_out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, par)?;

            if params.smart_saver && use_profile {
                let profile = match params.codec {
                    Mp4Codec::H264 => eAVEncH264VProfile_High.0 as u32,
                    Mp4Codec::Hevc => eAVEncH265VProfile_Main_420_8.0 as u32,
                };
                mt_out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
            }

            let stream_idx = writer.AddStream(&mt_out)?;

            let mt_in: IMFMediaType = MFCreateMediaType()?;
            mt_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            mt_in.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            mt_in.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mt_in.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
            mt_in.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
            mt_in.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, par)?;

            if !params.smart_saver {
                writer.SetInputMediaType(stream_idx, &mt_in, None)?;
            } else {
                let quality = quality_level_for_preset(params.bitrate_kbps, params.codec);
                let gop_frames = (fps.max(5) * params.keyframe_interval_secs.clamp(1, 10)).min(600);

                // Tier 1: Quality-Based VBR via pEncodingParameters
                let mut enc_attrs: Option<IMFAttributes> = None;
                let mut tier1_ok = false;
                if MFCreateAttributes(&mut enc_attrs, 3).is_ok() {
                    if let Some(a) = &enc_attrs {
                        let _ = a.SetUINT32(
                            &CODECAPI_AVEncCommonRateControlMode,
                            eAVEncCommonRateControlMode_Quality.0 as u32,
                        );
                        let _ = a.SetUINT32(&CODECAPI_AVEncCommonQuality, quality);
                        let _ = a.SetUINT32(&CODECAPI_AVEncMPVGOPSize, gop_frames);
                        tier1_ok = writer
                            .SetInputMediaType(stream_idx, &mt_in, Some(a))
                            .is_ok();
                    }
                }

                // Tier 2: Peak-Constrained VBR fallback if MFT rejects Quality mode
                if !tier1_ok {
                    let mut enc_attrs2: Option<IMFAttributes> = None;
                    let mut tier2_ok = false;
                    if MFCreateAttributes(&mut enc_attrs2, 3).is_ok() {
                        if let Some(a2) = &enc_attrs2 {
                            let _ = a2.SetUINT32(
                                &CODECAPI_AVEncCommonRateControlMode,
                                eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32,
                            );
                            let _ = a2.SetUINT32(&CODECAPI_AVEncCommonMaxBitRate, max_bps);
                            let _ = a2.SetUINT32(&CODECAPI_AVEncMPVGOPSize, gop_frames);
                            tier2_ok = writer
                                .SetInputMediaType(stream_idx, &mt_in, Some(a2))
                                .is_ok();
                        }
                    }

                    // Tier 3: Plain SetInputMediaType + smart avg_bps + ICodecAPI post-setup
                    if !tier2_ok {
                        writer.SetInputMediaType(stream_idx, &mt_in, None)?;
                    }
                }

                // Post-SetInputMediaType ICodecAPI tuning on the active encoder MFT
                let mut raw_codec: *mut std::ffi::c_void = std::ptr::null_mut();
                if writer
                    .GetServiceForStream(
                        stream_idx,
                        &GUID::zeroed(),
                        &ICodecAPI::IID,
                        &mut raw_codec,
                    )
                    .is_ok()
                {
                    if !raw_codec.is_null() {
                        let codec_api = ICodecAPI::from_raw(raw_codec);
                        if !tier1_ok {
                            if codec_api
                                .SetValue(
                                    &CODECAPI_AVEncCommonRateControlMode,
                                    &VARIANT::from(eAVEncCommonRateControlMode_Quality.0 as u32),
                                )
                                .is_ok()
                            {
                                let _ = codec_api.SetValue(
                                    &CODECAPI_AVEncCommonQuality,
                                    &VARIANT::from(quality),
                                );
                            }
                        }
                        let _ = codec_api.SetValue(
                            &CODECAPI_AVEncMPVGOPSize,
                            &VARIANT::from(gop_frames),
                        );
                        let _ = codec_api.SetValue(
                            &CODECAPI_AVEncCommonQualityVsSpeed,
                            &VARIANT::from(70u32),
                        );
                    }
                }
            }

            video_stream = Some(stream_idx);
        }

        let mut audio_stream = None;
        if with_audio {
            let mt_out: IMFMediaType = MFCreateMediaType()?;
            mt_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            mt_out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            mt_out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            mt_out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, TARGET_SAMPLE_RATE)?;
            mt_out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, TARGET_CHANNELS as u32)?;
            // 16000 bytes/sec = 128 kbps AAC (universally supported by Windows AAC MFT)
            mt_out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 16_000)?;

            let stream_idx = writer.AddStream(&mt_out)?;

            let mt_in: IMFMediaType = MFCreateMediaType()?;
            mt_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            mt_in.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            mt_in.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            mt_in.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, TARGET_SAMPLE_RATE)?;
            mt_in.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, TARGET_CHANNELS as u32)?;
            mt_in.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, (TARGET_CHANNELS * 2) as u32)?;
            mt_in.SetUINT32(
                &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                TARGET_SAMPLE_RATE * (TARGET_CHANNELS as u32) * 2,
            )?;

            writer.SetInputMediaType(stream_idx, &mt_in, None)?;
            audio_stream = Some(stream_idx);
        }

        writer.BeginWriting()?;

        Ok(Self {
            writer: Some(writer),
            video_stream,
            audio_stream,
            did_com_init,
            finalized: false,
        })
    }

    pub fn send_video_tick(&mut self, time_100ns: i64) {
        if let (Some(writer), Some(stream_idx)) = (&self.writer, self.video_stream) {
            unsafe {
                let _ = writer.SendStreamTick(stream_idx, time_100ns);
            }
        }
    }

    pub fn write_video_nv12(
        &mut self,
        nv12: &[u8],
        time_100ns: i64,
        dur_100ns: i64,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let Some(stream_idx) = self.video_stream else {
            return Ok(());
        };
        let Some(writer) = self.writer.as_ref() else {
            return Err("SinkWriter already finalized".into());
        };
        unsafe { Self::write_bytes(writer, stream_idx, nv12, time_100ns, dur_100ns) }
    }

    pub fn write_audio_pcm(
        &mut self,
        pcm_i16: &[i16],
        time_100ns: i64,
        dur_100ns: i64,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let Some(stream_idx) = self.audio_stream else {
            return Ok(());
        };
        let Some(writer) = self.writer.as_ref() else {
            return Err("SinkWriter already finalized".into());
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(pcm_i16.as_ptr() as *const u8, pcm_i16.len() * 2)
        };
        unsafe { Self::write_bytes(writer, stream_idx, bytes, time_100ns, dur_100ns) }
    }

    unsafe fn write_bytes(
        writer: &IMFSinkWriter,
        stream_idx: u32,
        bytes: &[u8],
        time_100ns: i64,
        dur_100ns: i64,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        if bytes.is_empty() {
            return Ok(());
        }
        let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
        let mut dst_ptr: *mut u8 = std::ptr::null_mut();
        buffer.Lock(&mut dst_ptr, None, None)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst_ptr, bytes.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes.len() as u32)?;

        let sample: IMFSample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(time_100ns)?;
        sample.SetSampleDuration(dur_100ns)?;
        writer.WriteSample(stream_idx, &sample)?;
        Ok(())
    }

    pub fn finalize(mut self) -> Result<(), Box<dyn Error + Send + Sync>> {
        if let Some(writer) = self.writer.take() {
            unsafe {
                writer.Finalize()?;
                drop(writer);
                let _ = MFShutdown();
                if self.did_com_init {
                    CoUninitialize();
                }
            }
        }
        self.finalized = true;
        Ok(())
    }
}

impl Drop for MfSinkEncoder {
    fn drop(&mut self) {
        if !self.finalized {
            if let Some(writer) = self.writer.take() {
                unsafe {
                    let _ = writer.Finalize();
                    drop(writer);
                    let _ = MFShutdown();
                    if self.did_com_init {
                        CoUninitialize();
                    }
                }
            }
            self.finalized = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_synthetic_ui_nv12(w: usize, h: usize, bar_x: usize) -> Vec<u8> {
        let y_len = w * h;
        let mut nv12 = vec![235u8; y_len + y_len / 2];
        // Light desktop background gradient + dark sidebar + crisp stripes + moving block
        for row in 0..h {
            let y_row = &mut nv12[row * w..(row + 1) * w];
            for col in 0..w {
                let mut luma = if col < 140 {
                    36u8
                } else if row < 48 {
                    58u8
                } else if (row % 24 < 2) || (col % 32 == 0) {
                    210u8
                } else {
                    244u8
                };
                if col >= bar_x && col < (bar_x + 90).min(w) && row >= 120 && row < 210 {
                    luma = 110;
                }
                y_row[col] = luma;
            }
        }
        // UV plane (neutral with colored accent on moving block)
        for row in 0..(h / 2) {
            let uv_row = &mut nv12[y_len + row * w..y_len + (row + 1) * w];
            for col in (0..w).step_by(2) {
                let in_bar = col >= bar_x && col < (bar_x + 90).min(w) && row >= 60 && row < 105;
                if in_bar {
                    uv_row[col] = 90;
                    uv_row[col + 1] = 200;
                } else {
                    uv_row[col] = 128;
                    uv_row[col + 1] = 128;
                }
            }
        }
        nv12
    }

    #[test]
    fn test_mf_mp4_sw_and_hw() {
        let dir = std::env::temp_dir();
        for enable_hw in [false, true] {
            let p = dir.join(format!("opalcam_test_hw_{enable_hw}.mp4"));
            let _ = std::fs::remove_file(&p);
            let res = unsafe {
                let did_com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).unwrap();
                let params = Mp4VideoParams {
                    width: 640,
                    height: 360,
                    fps: 30,
                    bitrate_kbps: 4_000,
                    codec: Mp4Codec::H264,
                    smart_saver: true,
                    keyframe_interval_secs: 4,
                    prefer_hardware: true,
                };
                let init = MfSinkEncoder::init_writer(&p, Some(params), true, enable_hw, true, did_com);
                match init {
                    Ok(mut enc) => {
                        let nv12 = vec![128u8; 640 * 360 * 3 / 2];
                        let pcm = vec![0i16; 960 * 2];
                        let vdur = 10_000_000i64 / 30;
                        let adur = (960i64 * 10_000_000) / 48_000;
                        let mut wr: Result<(), Box<dyn Error + Send + Sync>> = Ok(());
                        for i in 0..30i64 {
                            if let Err(e) = enc.write_video_nv12(&nv12, i * vdur, vdur) {
                                wr = Err(e);
                                break;
                            }
                        }
                        if wr.is_ok() {
                            for j in 0..50i64 {
                                if let Err(e) = enc.write_audio_pcm(&pcm, j * adur, adur) {
                                    wr = Err(e);
                                    break;
                                }
                            }
                        }
                        wr.and_then(|_| enc.finalize())
                    }
                    Err(e) => {
                        let _ = MFShutdown();
                        if did_com {
                            CoUninitialize();
                        }
                        Err(e)
                    }
                }
            };
            let sz = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let _ = std::fs::remove_file(&p);
            assert!(res.is_ok(), "enable_hw={enable_hw} failed: {res:?}");
            assert!(sz > 2048, "enable_hw={enable_hw} file too small: {sz}");
        }
    }

    #[test]
    fn test_smart_saver_dramatically_reduces_mp4_size() {
        let dir = std::env::temp_dir();
        let legacy_path = dir.join("opalcam_cmp_legacy_cbr.mp4");
        let smart_path = dir.join("opalcam_cmp_smart_h264.mp4");
        let hevc_path = dir.join("opalcam_cmp_smart_hevc.mp4");
        let _ = std::fs::remove_file(&legacy_path);
        let _ = std::fs::remove_file(&smart_path);
        let _ = std::fs::remove_file(&hevc_path);

        let w = 640usize;
        let h = 360usize;
        let fps = 30u32;
        let vdur = 10_000_000i64 / fps as i64;
        let static_frame = make_synthetic_ui_nv12(w, h, 200);

        // 1. Legacy CBR 8 Mbps writing all 60 frames
        let mut legacy_enc = MfSinkEncoder::new_mp4_with_params(
            &legacy_path,
            Mp4VideoParams {
                width: w as u32,
                height: h as u32,
                fps,
                bitrate_kbps: 8_000,
                codec: Mp4Codec::H264,
                smart_saver: false,
                keyframe_interval_secs: 4,
                prefer_hardware: true,
            },
            false,
        )
        .expect("legacy encoder init");
        for i in 0..60i64 {
            let f = if i < 45 {
                static_frame.clone()
            } else {
                make_synthetic_ui_nv12(w, h, 200 + ((i - 44) as usize) * 14)
            };
            legacy_enc.write_video_nv12(&f, i * vdur, vdur).unwrap();
        }
        legacy_enc.finalize().unwrap();
        let legacy_bytes = std::fs::metadata(&legacy_path).unwrap().len();

        // 2. Smart H.264 Quality-VBR + High Profile + static-frame VFR deduplication (45 static + 15 moving)
        let mut smart_enc = MfSinkEncoder::new_mp4_with_params(
            &smart_path,
            Mp4VideoParams {
                width: w as u32,
                height: h as u32,
                fps,
                bitrate_kbps: 8_000,
                codec: Mp4Codec::H264,
                smart_saver: true,
                keyframe_interval_secs: 4,
                prefer_hardware: true,
            },
            false,
        )
        .expect("smart h264 encoder init");

        // Emit frames mimicking encoder::record_video_session 1-slot pending VFR
        let mut pending_pts = 0i64;
        let mut pending_dur = vdur;
        let mut static_run = 0u32;
        let max_skip = (fps / 2).max(1);
        let mut last_x = 200usize;
        let mut current_frame = static_frame.clone();
        for i in 1..60i64 {
            let cur_x = if i < 45 { 200 } else { 200 + ((i - 44) as usize) * 14 };
            let pts = i * vdur;
            if cur_x == last_x && static_run < max_skip {
                pending_dur += vdur;
                static_run += 1;
                smart_enc.send_video_tick(pts);
            } else {
                let dur = (pts - pending_pts).max(vdur);
                smart_enc.write_video_nv12(&current_frame, pending_pts, dur).unwrap();
                if cur_x != last_x {
                    current_frame = make_synthetic_ui_nv12(w, h, cur_x);
                }
                last_x = cur_x;
                pending_pts = pts;
                pending_dur = vdur;
                static_run = 0;
            }
        }
        smart_enc.write_video_nv12(&current_frame, pending_pts, pending_dur).unwrap();
        smart_enc.finalize().unwrap();
        let smart_bytes = std::fs::metadata(&smart_path).unwrap().len();

        let saved_pct = 100.0 * (1.0 - (smart_bytes as f64 / legacy_bytes as f64));
        println!(
            "[SIZE TEST] legacy_cbr_8m={} bytes, smart_h264={} bytes (saved {:.1}%)",
            legacy_bytes, smart_bytes, saved_pct
        );

        let _ = std::fs::remove_file(&legacy_path);
        let _ = std::fs::remove_file(&smart_path);

        assert!(smart_bytes > 1024, "smart mp4 too small: {smart_bytes}");
        assert!(
            smart_bytes * 2 < legacy_bytes,
            "expected >50% reduction: legacy={legacy_bytes}, smart={smart_bytes}"
        );

        // 3. Optional HEVC check if host supports HEVC encoder MFT
        if is_hevc_supported_blocking() {
            let mut hevc_enc = MfSinkEncoder::new_mp4_with_params(
                &hevc_path,
                Mp4VideoParams {
                    width: w as u32,
                    height: h as u32,
                    fps,
                    bitrate_kbps: 8_000,
                    codec: Mp4Codec::Hevc,
                    smart_saver: true,
                    keyframe_interval_secs: 4,
                    prefer_hardware: true,
                },
                false,
            )
            .expect("smart hevc encoder init");
            for i in 0..16i64 {
                let cur_x = 200 + (i as usize) * 14;
                let f = make_synthetic_ui_nv12(w, h, cur_x);
                hevc_enc.write_video_nv12(&f, i * vdur, vdur).unwrap();
            }
            hevc_enc.finalize().unwrap();
            let hevc_bytes = std::fs::metadata(&hevc_path).unwrap().len();
            let _ = std::fs::remove_file(&hevc_path);
            println!("[SIZE TEST] smart_hevc={} bytes", hevc_bytes);
            assert!(hevc_bytes > 1024 && hevc_bytes * 2 < legacy_bytes);
        } else {
            println!("[SIZE TEST] HEVC encoder MFT not present on host; H.264 Smart VBR active.");
        }
    }
}
