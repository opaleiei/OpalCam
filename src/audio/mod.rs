use crate::state::{AppState, AudioDeviceInfo, RecordingStatus};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eMultimedia, eRender, EDataFlow, IAudioCaptureClient, IAudioClient,
    IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};

pub const TARGET_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_CHANNELS: u16 = 2;
const MAX_RING_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize) * 2 * 2; // 2 seconds stereo f32

const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const KSDATAFORMAT_SUBTYPE_PCM: GUID =
    GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

pub struct AudioRingBuffers {
    sys_rings: Mutex<HashMap<String, VecDeque<f32>>>,
    mic_rings: Mutex<HashMap<String, VecDeque<f32>>>,
}

impl AudioRingBuffers {
    pub fn new() -> Self {
        Self {
            sys_rings: Mutex::new(HashMap::new()),
            mic_rings: Mutex::new(HashMap::new()),
        }
    }

    pub fn clear(&self) {
        for q in self.sys_rings.lock().unwrap().values_mut() {
            q.clear();
        }
        for q in self.mic_rings.lock().unwrap().values_mut() {
            q.clear();
        }
    }

    pub fn push_silence(&self, is_loopback: bool, key: &str, stereo_frames: usize) {
        let n = stereo_frames * 2;
        if n == 0 {
            return;
        }
        let mut map = if is_loopback {
            self.sys_rings.lock().unwrap()
        } else {
            self.mic_rings.lock().unwrap()
        };
        let ring = map
            .entry(key.to_string())
            .or_insert_with(|| VecDeque::with_capacity(TARGET_SAMPLE_RATE as usize * 2));
        if n >= MAX_RING_SAMPLES {
            ring.clear();
            ring.resize(MAX_RING_SAMPLES, 0.0);
        } else {
            let overflow = (ring.len() + n).saturating_sub(MAX_RING_SAMPLES);
            if overflow > 0 {
                ring.drain(..overflow);
            }
            ring.resize(ring.len() + n, 0.0);
        }
    }

    pub fn push_endpoint_samples(&self, is_loopback: bool, key: &str, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let mut map = if is_loopback {
            self.sys_rings.lock().unwrap()
        } else {
            self.mic_rings.lock().unwrap()
        };
        let ring = map
            .entry(key.to_string())
            .or_insert_with(|| VecDeque::with_capacity(TARGET_SAMPLE_RATE as usize * 2));
        for &s in samples {
            if ring.len() >= MAX_RING_SAMPLES {
                ring.pop_front();
            }
            ring.push_back(s);
        }
    }

    pub fn remove_endpoint(&self, is_loopback: bool, key: &str) {
        let mut map = if is_loopback {
            self.sys_rings.lock().unwrap()
        } else {
            self.mic_rings.lock().unwrap()
        };
        map.remove(key);
    }

    /// Mixes up to `stereo_frames` frames from all active system + mic endpoint rings in parallel
    /// (filling silence when silent/empty) into 16-bit interleaved stereo PCM (`stereo_frames * 2` i16 samples).
    pub fn drain_mixed_i16(
        &self,
        stereo_frames: usize,
        use_sys: bool,
        sys_vol: f32,
        use_mic: bool,
        mic_vol: f32,
        out_i16: &mut Vec<i16>,
    ) {
        let total_samples = stereo_frames * 2;
        out_i16.clear();
        out_i16.reserve(total_samples);
        if total_samples == 0 {
            return;
        }

        let mut stack_buf = [0.0f32; 1920];
        let mut heap_buf = Vec::new();
        let mixed: &mut [f32] = if total_samples <= stack_buf.len() {
            &mut stack_buf[..total_samples]
        } else {
            heap_buf.resize(total_samples, 0.0f32);
            &mut heap_buf[..]
        };

        {
            let mut sys_map = self.sys_rings.lock().unwrap();
            for ring in sys_map.values_mut() {
                let avail = ring.len().min(total_samples);
                if use_sys {
                    for (dst, s) in mixed[..avail].iter_mut().zip(ring.drain(..avail)) {
                        *dst += s * sys_vol;
                    }
                } else {
                    ring.drain(..avail);
                }
            }
        }

        {
            let mut mic_map = self.mic_rings.lock().unwrap();
            for ring in mic_map.values_mut() {
                let avail = ring.len().min(total_samples);
                if use_mic {
                    for (dst, m) in mixed[..avail].iter_mut().zip(ring.drain(..avail)) {
                        *dst += m * mic_vol;
                    }
                } else {
                    ring.drain(..avail);
                }
            }
        }

        for &val in mixed.iter() {
            let sample = (soft_clip(val) * 32767.0)
                .round()
                .clamp(-32768.0, 32767.0) as i16;
            out_i16.push(sample);
        }
    }
}

pub fn enumerate_endpoints(flow: EDataFlow) -> Vec<AudioDeviceInfo> {
    let mut result = Vec::new();
    unsafe {
        let did_init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        if let Ok(enumerator) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        {
            if let Ok(collection) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) {
                let count = collection.GetCount().unwrap_or(0);
                for idx in 0..count {
                    if let Ok(dev) = collection.Item(idx) {
                        let id = dev
                            .GetId()
                            .ok()
                            .map(|p| pwstr_to_string_and_free(p))
                            .unwrap_or_default();
                        let fallback = if flow == eRender {
                            format!("Speaker {}", idx + 1)
                        } else {
                            format!("Microphone {}", idx + 1)
                        };
                        let name = device_friendly_name(&dev).unwrap_or(fallback);
                        if !id.is_empty() {
                            result.push(AudioDeviceInfo { id, name });
                        }
                    }
                }
            }
        }
        if did_init {
            CoUninitialize();
        }
    }
    result
}

unsafe fn query_default_endpoint_id(flow: EDataFlow) -> Option<String> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    let dev = if flow == eRender {
        enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))
            .ok()?
    } else {
        enumerator
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .or_else(|_| enumerator.GetDefaultAudioEndpoint(eCapture, eMultimedia))
            .ok()?
    };
    let id = dev.GetId().ok().map(|p| pwstr_to_string_and_free(p))?;
    if id.is_empty() {
        None
    } else {
        Some(id)
    }
}

unsafe fn pwstr_to_string_and_free(pwstr: PWSTR) -> String {
    if pwstr.is_null() {
        return String::new();
    }
    let s = pwstr.to_string().unwrap_or_default();
    CoTaskMemFree(Some(pwstr.0 as *const _));
    s
}

unsafe fn device_friendly_name(device: &IMMDevice) -> Option<String> {
    let store = device.OpenPropertyStore(STGM_READ).ok()?;
    let prop = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
    let name = prop.to_string();
    if name.trim().is_empty() {
        None
    } else {
        Some(name)
    }
}

#[derive(Clone, Copy)]
struct ParsedWaveFmt {
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    is_float: bool,
    block_align: usize,
}

unsafe fn parse_wave_format(fmt_ptr: *const WAVEFORMATEX) -> Option<ParsedWaveFmt> {
    if fmt_ptr.is_null() {
        return None;
    }
    let wf = *fmt_ptr;
    let is_float = match wf.wFormatTag {
        3 => true, // WAVE_FORMAT_IEEE_FLOAT
        1 => false,
        0xFFFE => {
            // WAVE_FORMAT_EXTENSIBLE
            let ext = *(fmt_ptr as *const WAVEFORMATEXTENSIBLE);
            let sub = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
                true
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                false
            } else {
                wf.wBitsPerSample == 32
            }
        }
        _ => wf.wBitsPerSample == 32,
    };

    Some(ParsedWaveFmt {
        sample_rate: wf.nSamplesPerSec.max(8_000),
        channels: wf.nChannels.max(1),
        bits_per_sample: wf.wBitsPerSample,
        is_float,
        block_align: wf.nBlockAlign as usize,
    })
}

#[inline]
fn soft_clip(x: f32) -> f32 {
    let ax = x.abs();
    if ax <= 0.85 {
        x
    } else {
        let compressed = 0.85 + 0.15 * ((ax - 0.85) / 0.15).tanh();
        compressed.copysign(x)
    }
}

#[inline]
fn read_pcm_sample(raw: &[u8], off: usize, bits_per_sample: u16, is_float: bool) -> f32 {
    if is_float && bits_per_sample == 32 && off + 4 <= raw.len() {
        f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
    } else if !is_float && bits_per_sample == 16 && off + 2 <= raw.len() {
        i16::from_le_bytes([raw[off], raw[off + 1]]) as f32 / 32768.0
    } else if !is_float && bits_per_sample == 24 && off + 3 <= raw.len() {
        let raw_i32 =
            ((raw[off + 2] as i32) << 24) | ((raw[off + 1] as i32) << 16) | ((raw[off] as i32) << 8);
        (raw_i32 >> 8) as f32 / 8_388_608.0
    } else if !is_float && bits_per_sample == 32 && off + 4 <= raw.len() {
        i32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]) as f32
            / 2_147_483_648.0
    } else {
        0.0
    }
}

#[inline]
fn decode_frame_stereo(
    raw: &[u8],
    base: usize,
    ch: usize,
    byte_per_ch: usize,
    bits_per_sample: u16,
    is_float: bool,
) -> (f32, f32, f32) {
    let s0 = read_pcm_sample(raw, base, bits_per_sample, is_float);
    if ch <= 1 {
        return (s0, s0, s0.abs());
    }
    let s1 = read_pcm_sample(raw, base + byte_per_ch, bits_per_sample, is_float);
    if ch == 2 {
        return (s0, s1, s0.abs().max(s1.abs()));
    }
    let mut l = s0;
    let mut r = s1;
    let mut peak = s0.abs().max(s1.abs());
    for c in 2..ch {
        let s = read_pcm_sample(raw, base + c * byte_per_ch, bits_per_sample, is_float);
        peak = peak.max(s.abs());
        if c % 2 == 0 {
            l += s;
        } else {
            r += s;
        }
    }
    (soft_clip(l), soft_clip(r), peak)
}

/// Computes only peak level `[0.0, 1.0]` without allocating or resampling (used while idle).
pub fn compute_packet_peak(
    raw: &[u8],
    num_frames: usize,
    channels: u16,
    bits_per_sample: u16,
    is_float: bool,
    block_align: usize,
) -> f32 {
    if num_frames == 0 || block_align == 0 {
        return 0.0;
    }
    let ch = channels as usize;
    let byte_per_ch = (bits_per_sample as usize) / 8;
    let mut peak = 0.0f32;
    for f in 0..num_frames {
        let base = f * block_align;
        if base + block_align > raw.len() {
            break;
        }
        let (_, _, f_peak) =
            decode_frame_stereo(raw, base, ch, byte_per_ch, bits_per_sample, is_float);
        peak = peak.max(f_peak);
    }
    peak.clamp(0.0, 1.0)
}

/// Converts raw WASAPI packet bytes into stereo f32 at `TARGET_SAMPLE_RATE` (48,000 Hz)
/// and returns (converted_stereo_samples, peak_level_0_to_1).
pub fn convert_and_resample_packet(
    raw: &[u8],
    num_frames: usize,
    src_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    is_float: bool,
    block_align: usize,
) -> (Vec<f32>, f32) {
    if num_frames == 0 || block_align == 0 {
        return (Vec::new(), 0.0);
    }
    let ch = channels as usize;
    let mut stereo_src = Vec::with_capacity(num_frames * 2);
    let mut peak = 0.0f32;
    let byte_per_ch = (bits_per_sample as usize) / 8;

    for f in 0..num_frames {
        let base = f * block_align;
        if base + block_align > raw.len() {
            break;
        }
        let (l, r, f_peak) =
            decode_frame_stereo(raw, base, ch, byte_per_ch, bits_per_sample, is_float);
        peak = peak.max(f_peak);
        stereo_src.push(l);
        stereo_src.push(r);
    }

    if src_rate == TARGET_SAMPLE_RATE {
        return (stereo_src, peak.clamp(0.0, 1.0));
    }

    let in_frames = stereo_src.len() / 2;
    if in_frames == 0 {
        return (Vec::new(), 0.0);
    }
    let out_frames =
        ((in_frames as f64) * (TARGET_SAMPLE_RATE as f64) / (src_rate as f64)).round() as usize;
    let out_frames = out_frames.max(1);
    let mut resampled = Vec::with_capacity(out_frames * 2);

    for i in 0..out_frames {
        let pos = (i as f64) * (src_rate as f64) / (TARGET_SAMPLE_RATE as f64);
        let idx0 = (pos.floor() as usize).min(in_frames - 1);
        let idx1 = (idx0 + 1).min(in_frames - 1);
        let frac = (pos - idx0 as f64) as f32;

        let l0 = stereo_src[idx0 * 2];
        let r0 = stereo_src[idx0 * 2 + 1];
        let l1 = stereo_src[idx1 * 2];
        let r1 = stereo_src[idx1 * 2 + 1];

        resampled.push(l0 + (l1 - l0) * frac);
        resampled.push(r0 + (r1 - r0) * frac);
    }

    (resampled, peak.clamp(0.0, 1.0))
}

struct WorkerEntry {
    stop: Arc<AtomicBool>,
    peak_bits: Arc<AtomicU32>,
}

pub fn spawn_audio_monitor_threads(
    state: Arc<AppState>,
    rings: Arc<AudioRingBuffers>,
    shutdown: Arc<AtomicBool>,
) {
    std::thread::Builder::new()
        .name("opalcam-audio-mgr".into())
        .spawn(move || {
            run_audio_coordinator(state, rings, shutdown);
        })
        .ok();
}

fn resolve_target_ids(
    selection: &Option<String>,
    devices: &[AudioDeviceInfo],
    default_id: Option<&str>,
) -> HashSet<String> {
    let mut targets = HashSet::new();
    match selection.as_deref() {
        None => {
            for d in devices {
                targets.insert(d.id.clone());
            }
            if targets.is_empty() {
                if let Some(def) = default_id {
                    targets.insert(def.to_string());
                }
            }
        }
        Some("default") => {
            if let Some(def) = default_id {
                targets.insert(def.to_string());
            } else if let Some(first) = devices.first() {
                targets.insert(first.id.clone());
            }
        }
        Some(specific) => {
            if devices.iter().any(|d| d.id == specific) {
                targets.insert(specific.to_string());
            } else if let Some(def) = default_id {
                targets.insert(def.to_string());
            } else if let Some(first) = devices.first() {
                targets.insert(first.id.clone());
            }
        }
    }
    targets
}

fn run_audio_coordinator(
    state: Arc<AppState>,
    rings: Arc<AudioRingBuffers>,
    shutdown: Arc<AtomicBool>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let mut active_sys: HashMap<String, WorkerEntry> = HashMap::new();
    let mut active_mic: HashMap<String, WorkerEntry> = HashMap::new();
    let mut last_enum = Instant::now() - Duration::from_secs(10);
    let mut last_epoch = 0u64;
    let mut speakers: Vec<AudioDeviceInfo> = Vec::new();
    let mut mics: Vec<AudioDeviceInfo> = Vec::new();
    let mut def_speaker: Option<String> = None;
    let mut def_mic: Option<String> = None;

    while !shutdown.load(Ordering::Relaxed) {
        let explicit_refresh = state.audio_refresh_requested.swap(false, Ordering::AcqRel);
        let periodic_refresh = last_enum.elapsed() >= Duration::from_secs(4);

        if explicit_refresh || periodic_refresh {
            speakers = enumerate_endpoints(eRender);
            mics = enumerate_endpoints(eCapture);
            unsafe {
                def_speaker = query_default_endpoint_id(eRender);
                def_mic = query_default_endpoint_id(eCapture);
            }
            *state.speaker_devices.lock().unwrap() = speakers.clone();
            *state.mic_devices.lock().unwrap() = mics.clone();
            state.audio_refreshing.store(false, Ordering::Release);
            last_enum = Instant::now();
            last_epoch = 0; // force reconcile after enumeration
        }

        let cur_epoch = state.audio_config_epoch.load(Ordering::Acquire);
        if cur_epoch != last_epoch {
            last_epoch = cur_epoch;
            let (sel_spk, sel_mic) = {
                let cfg = state.config.lock().unwrap();
                (cfg.selected_speaker_id.clone(), cfg.selected_mic_id.clone())
            };

            let target_sys = resolve_target_ids(&sel_spk, &speakers, def_speaker.as_deref());
            let target_mic = resolve_target_ids(&sel_mic, &mics, def_mic.as_deref());

            reconcile_workers(true, &target_sys, &mut active_sys, &state, &rings, &shutdown);
            reconcile_workers(false, &target_mic, &mut active_mic, &state, &rings, &shutdown);
        }

        // Update UI peak meters from max active endpoint in each group
        let sys_peak = active_sys
            .values()
            .map(|w| f32::from_bits(w.peak_bits.load(Ordering::Relaxed)))
            .fold(0.0f32, f32::max);
        let mic_peak = active_mic
            .values()
            .map(|w| f32::from_bits(w.peak_bits.load(Ordering::Relaxed)))
            .fold(0.0f32, f32::max);
        state.set_system_peak(sys_peak);
        state.set_mic_peak(mic_peak);

        std::thread::sleep(Duration::from_millis(30));
    }

    for (id, w) in active_sys.drain() {
        w.stop.store(true, Ordering::Relaxed);
        rings.remove_endpoint(true, &id);
    }
    for (id, w) in active_mic.drain() {
        w.stop.store(true, Ordering::Relaxed);
        rings.remove_endpoint(false, &id);
    }

    unsafe {
        CoUninitialize();
    }
}

fn reconcile_workers(
    is_loopback: bool,
    targets: &HashSet<String>,
    active: &mut HashMap<String, WorkerEntry>,
    state: &Arc<AppState>,
    rings: &Arc<AudioRingBuffers>,
    shutdown: &Arc<AtomicBool>,
) {
    let to_remove: Vec<String> = active
        .keys()
        .filter(|id| !targets.contains(*id))
        .cloned()
        .collect();
    for id in to_remove {
        if let Some(w) = active.remove(&id) {
            w.stop.store(true, Ordering::Release);
            rings.remove_endpoint(is_loopback, &id);
        }
    }

    for id in targets {
        if !active.contains_key(id) {
            let stop = Arc::new(AtomicBool::new(false));
            let peak_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
            let stop_cl = stop.clone();
            let peak_cl = peak_bits.clone();
            let id_cl = id.clone();
            let state_cl = state.clone();
            let rings_cl = rings.clone();
            let shut_cl = shutdown.clone();

            std::thread::Builder::new()
                .name("opalcam-aud-ep".into())
                .spawn(move || {
                    run_endpoint_worker(
                        is_loopback,
                        id_cl,
                        state_cl,
                        rings_cl,
                        stop_cl,
                        shut_cl,
                        peak_cl,
                    );
                })
                .ok();

            active.insert(id.clone(), WorkerEntry { stop, peak_bits });
        }
    }
}

fn run_endpoint_worker(
    is_loopback: bool,
    device_id: String,
    state: Arc<AppState>,
    rings: Arc<AudioRingBuffers>,
    worker_stop: Arc<AtomicBool>,
    global_shutdown: Arc<AtomicBool>,
    peak_bits: Arc<AtomicU32>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    while !worker_stop.load(Ordering::Relaxed) && !global_shutdown.load(Ordering::Relaxed) {
        let res = unsafe {
            capture_endpoint_session(
                is_loopback,
                &device_id,
                &state,
                &rings,
                &worker_stop,
                &global_shutdown,
                &peak_bits,
            )
        };
        if res.is_err() {
            peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
            for _ in 0..10 {
                if worker_stop.load(Ordering::Relaxed)
                    || global_shutdown.load(Ordering::Relaxed)
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(75));
            }
        }
    }

    peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
    rings.remove_endpoint(is_loopback, &device_id);
    unsafe {
        CoUninitialize();
    }
}

unsafe fn init_autoconvert_48k_stereo(
    audio_client: &IAudioClient,
    base_flag: u32,
) -> windows::core::Result<ParsedWaveFmt> {
    let target_fmt = WAVEFORMATEX {
        wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
        nChannels: TARGET_CHANNELS,
        nSamplesPerSec: TARGET_SAMPLE_RATE,
        nAvgBytesPerSec: TARGET_SAMPLE_RATE * (TARGET_CHANNELS as u32) * 4,
        nBlockAlign: TARGET_CHANNELS * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let auto_flags =
        base_flag | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    audio_client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        auto_flags,
        5_000_000,
        0,
        &target_fmt,
        None,
    )?;
    Ok(ParsedWaveFmt {
        sample_rate: TARGET_SAMPLE_RATE,
        channels: TARGET_CHANNELS,
        bits_per_sample: 32,
        is_float: true,
        block_align: (TARGET_CHANNELS * 4) as usize,
    })
}

unsafe fn init_native_mix_format(
    audio_client: &IAudioClient,
    base_flag: u32,
) -> windows::core::Result<ParsedWaveFmt> {
    let mix_ptr = audio_client.GetMixFormat()?;
    let parsed = parse_wave_format(mix_ptr);
    let init_res = audio_client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        base_flag,
        5_000_000,
        0,
        mix_ptr,
        None,
    );
    CoTaskMemFree(Some(mix_ptr as *const _));
    init_res?;
    parsed.ok_or_else(windows::core::Error::from_win32)
}

unsafe fn capture_endpoint_session(
    is_loopback: bool,
    device_id: &str,
    state: &Arc<AppState>,
    rings: &Arc<AudioRingBuffers>,
    worker_stop: &Arc<AtomicBool>,
    global_shutdown: &Arc<AtomicBool>,
    peak_bits: &Arc<AtomicU32>,
) -> windows::core::Result<()> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let wide: Vec<u16> = device_id.encode_utf16().chain(Some(0)).collect();
    let device: IMMDevice = enumerator.GetDevice(PCWSTR(wide.as_ptr()))?;
    let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

    let base_flag = if is_loopback {
        AUDCLNT_STREAMFLAGS_LOOPBACK
    } else {
        0
    };

    // Capture microphones in native MixFormat first (preserves mono/4-ch arrays & Windows mic boost APO)
    let fmt = if is_loopback {
        init_autoconvert_48k_stereo(&audio_client, base_flag)
            .or_else(|_| init_native_mix_format(&audio_client, base_flag))?
    } else {
        init_native_mix_format(&audio_client, base_flag)
            .or_else(|_| init_autoconvert_48k_stereo(&audio_client, base_flag))?
    };

    let capture_client: IAudioCaptureClient = audio_client.GetService()?;
    audio_client.Start()?;

    let mut smooth_peak = 0.0f32;
    let mut last_packet_at = Instant::now();

    while !worker_stop.load(Ordering::Relaxed) && !global_shutdown.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(12));

        let mut packet_len = capture_client.GetNextPacketSize()?;

        let mut got_packet = false;
        while packet_len > 0 {
            got_packet = true;
            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            let mut num_frames = 0u32;
            let mut buf_flags = 0u32;
            capture_client.GetBuffer(&mut data_ptr, &mut num_frames, &mut buf_flags, None, None)?;

            let is_silent = (buf_flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
            let is_recording = state.status() == RecordingStatus::Recording;

            if is_silent || data_ptr.is_null() {
                smooth_peak *= 0.82;
                if is_recording && num_frames > 0 {
                    let out_frames = ((num_frames as f64) * (TARGET_SAMPLE_RATE as f64)
                        / (fmt.sample_rate as f64))
                        .round() as usize;
                    if out_frames > 0 {
                        rings.push_silence(is_loopback, device_id, out_frames);
                    }
                }
            } else {
                let raw_len = (num_frames as usize) * fmt.block_align;
                let raw = std::slice::from_raw_parts(data_ptr, raw_len);
                let peak = if is_recording {
                    let (samples, peak) = convert_and_resample_packet(
                        raw,
                        num_frames as usize,
                        fmt.sample_rate,
                        fmt.channels,
                        fmt.bits_per_sample,
                        fmt.is_float,
                        fmt.block_align,
                    );
                    if !samples.is_empty() {
                        rings.push_endpoint_samples(is_loopback, device_id, &samples);
                    }
                    peak
                } else {
                    compute_packet_peak(
                        raw,
                        num_frames as usize,
                        fmt.channels,
                        fmt.bits_per_sample,
                        fmt.is_float,
                        fmt.block_align,
                    )
                };
                smooth_peak = peak.max(smooth_peak * 0.85);
            }

            let _ = capture_client.ReleaseBuffer(num_frames);
            packet_len = capture_client.GetNextPacketSize()?;
        }

        if got_packet {
            last_packet_at = Instant::now();
        } else {
            smooth_peak *= 0.88;
            // Re-open wedged mic/virtual-mic streams (e.g. sleep/wake or BT HFP profile switch)
            if !is_loopback && last_packet_at.elapsed() >= Duration::from_millis(1500) {
                return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                    0x88890004u32 as i32,
                )));
            }
        }
        peak_bits.store(smooth_peak.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    let _ = audio_client.Stop();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pcm16_mono_to_48k_stereo_resampling() {
        let mut raw = Vec::new();
        for i in 0..240i16 {
            let val = (i * 100) as i16;
            raw.extend_from_slice(&val.to_le_bytes());
        }
        let (out, peak) = convert_and_resample_packet(&raw, 240, 24_000, 1, 16, false, 2);
        assert_eq!(out.len(), 960);
        assert!(peak > 0.5 && peak < 1.0);
    }

    #[test]
    fn test_pcm24_stereo_conversion() {
        // Half-scale positive 24-bit signed sample (0x400000 = 4194304 -> ~0.5)
        let sample_bytes = [0x00u8, 0x00, 0x40];
        let mut raw = Vec::new();
        for _ in 0..4 {
            raw.extend_from_slice(&sample_bytes);
            raw.extend_from_slice(&sample_bytes);
        }
        let (out, peak) = convert_and_resample_packet(&raw, 4, 48_000, 2, 24, false, 6);
        assert_eq!(out.len(), 8);
        assert!((peak - 0.5).abs() < 0.01);
        assert!((out[0] - 0.5).abs() < 0.01);
    }

    #[test]
    fn test_ring_mixer_fills_silence_when_empty() {
        let rings = AudioRingBuffers::new();
        let mut out = Vec::new();
        rings.drain_mixed_i16(960, true, 1.0, false, 1.0, &mut out);
        assert_eq!(out.len(), 1920);
        assert!(out.iter().all(|&s| s == 0));
    }

    #[test]
    fn test_multi_endpoint_parallel_mix() {
        let rings = AudioRingBuffers::new();
        let silent = vec![0.0f32; 960 * 2];
        let active = vec![0.5f32; 960 * 2];
        rings.push_endpoint_samples(false, "virtual_mic", &silent);
        rings.push_endpoint_samples(false, "realtek_mic", &active);

        let mut out = Vec::new();
        rings.drain_mixed_i16(960, false, 1.0, true, 1.0, &mut out);
        assert_eq!(out.len(), 960 * 2);
        // 0.0 + 0.5 = 0.5 -> ~16384 in i16
        assert!((out[0] - 16384).abs() <= 2);
        assert!((out[out.len() - 1] - 16384).abs() <= 2);
    }

    #[test]
    fn test_compute_packet_peak_and_push_silence() {
        let mut raw = Vec::new();
        for i in 0..240i16 {
            let val = (i * 100) as i16;
            raw.extend_from_slice(&val.to_le_bytes());
        }
        let (_, expected_peak) = convert_and_resample_packet(&raw, 240, 24_000, 1, 16, false, 2);
        let peak = compute_packet_peak(&raw, 240, 1, 16, false, 2);
        assert!((peak - expected_peak).abs() < 1e-6);

        let rings = AudioRingBuffers::new();
        rings.push_endpoint_samples(true, "spk", &[0.25, -0.25]);
        rings.push_silence(true, "spk", 4);
        let mut out = Vec::new();
        rings.drain_mixed_i16(5, true, 1.0, false, 1.0, &mut out);
        assert_eq!(out.len(), 10);
        assert!(out[0] > 0 && out[1] < 0);
        assert!(out[2..].iter().all(|&s| s == 0));
    }

    #[test]
    fn test_4ch_mic_array_folds_all_channels_and_computes_peak() {
        // 4 channels f32 @ 48kHz: ch0=0, ch1=0, ch2=0.4, ch3=-0.25
        let mut raw = Vec::new();
        for _ in 0..4 {
            raw.extend_from_slice(&0.0f32.to_le_bytes());
            raw.extend_from_slice(&0.0f32.to_le_bytes());
            raw.extend_from_slice(&0.4f32.to_le_bytes());
            raw.extend_from_slice(&(-0.25f32).to_le_bytes());
        }
        let peak = compute_packet_peak(&raw, 4, 4, 32, true, 16);
        assert!((peak - 0.4).abs() < 1e-5);
        let (out, resamp_peak) = convert_and_resample_packet(&raw, 4, 48_000, 4, 32, true, 16);
        assert_eq!(out.len(), 8);
        assert!((resamp_peak - 0.4).abs() < 1e-5);
        assert!((out[0] - 0.4).abs() < 1e-5);
        assert!((out[1] - (-0.25)).abs() < 1e-5);
    }

    #[test]
    fn test_high_mic_gain_400_percent_boosts_without_overflow() {
        let rings = AudioRingBuffers::new();
        // Quiet mic 0.05 boosted by 400% -> 0.20 (~6553 i16)
        rings.push_endpoint_samples(false, "quiet_mic", &[0.05f32; 4]);
        // Loud mic 0.6 boosted by 400% -> 2.4 -> soft-clipped cleanly below 32767
        rings.push_endpoint_samples(false, "quiet_mic", &[0.6f32; 4]);

        let mut out = Vec::new();
        rings.drain_mixed_i16(4, false, 1.0, true, 4.0, &mut out);
        assert_eq!(out.len(), 8);
        assert!((out[0] - 6553).abs() <= 2);
        assert!(out[4] > 31_000);
    }
}
