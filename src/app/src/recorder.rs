use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::config;

/// Pause state of the record-all capture; the widget's pause button flips it.
pub static PAUSED: AtomicBool = AtomicBool::new(false);
/// Raw RMS of the last mic callback (f32 bits); the widget's LED reads it.
pub static MIC_RMS: AtomicU32 = AtomicU32::new(0);
/// Epoch milliseconds when the recording started; the widget's timer reads it.
pub static START_MS: AtomicU64 = AtomicU64::new(0);

pub fn toggle_pause() {
    PAUSED.store(!PAUSED.load(Ordering::Relaxed), Ordering::Relaxed);
}

pub fn is_paused() -> bool {
    PAUSED.load(Ordering::Relaxed)
}

/// Running mic+loopback recording; send on stop_tx (or drop it) to stop.
#[allow(dead_code)]
pub struct Recording {
    stop_tx: Sender<()>,
}

/// Start mic + system-audio (loopback) capture. The spawned thread writes a
/// stereo WAV on stop (left = mic, right = system audio), then hands the
/// mixed 16 kHz samples to the transcribe thread for the .txt + synthesis.
pub fn start(tx: Sender<crate::transcribe::Cmd>) -> Option<Recording> {
    let t0 = std::time::Instant::now();
    let (stop_tx, stop_rx) = channel::<()>();
    PAUSED.store(false, Ordering::Relaxed);
    START_MS.store(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
        Ordering::Relaxed,
    );
    let mic_buf = Arc::new(Mutex::new(Vec::<i16>::new()));
    let loop_buf = Arc::new(Mutex::new(Vec::<i16>::new()));
    let mic_rate = Arc::new(Mutex::new(48_000u32));

    let mic_stream = {
        log::info!("recorder: opening mic stream");
        let s = open_mic_stream(mic_buf.clone(), mic_rate.clone());
        log::info!("recorder: mic stream open: {}", s.is_some());
        s
    }?;

    let path = config::recordings_dir().join(format!("whisper_{}.wav", local_stamp()));
    let t_mic = mic_buf;
    let t_loop = loop_buf;
    let t_rate = mic_rate;
    let thread_path = path.clone();
    std::thread::Builder::new()
        .name("record-all".into())
        .spawn(move || {
            log::info!("recorder: loopback thread starting");
            if let Err(e) = loopback_loop(stop_rx, &t_loop, t0) {
                log::error!("loopback: {e}");
            }
            drop(mic_stream);
            finalize(&thread_path, &t_mic, &t_loop, *t_rate.lock().unwrap());
            // Mixed mono 16 kHz for whisper: mic + system audio averaged.
            let mic = t_mic.lock().unwrap();
            let sys = t_loop.lock().unwrap();
            let mic16 = crate::audio::resample(&mic, *t_rate.lock().unwrap());
            let sys16 = crate::audio::resample(&sys, 48_000);
            drop(mic);
            drop(sys);
            let n = mic16.len().max(sys16.len());
            let mixed: Vec<i16> = (0..n)
                .map(|i| {
                    let m = mic16.get(i).copied().unwrap_or(0) as i32;
                    let s = sys16.get(i).copied().unwrap_or(0) as i32;
                    ((m + s) / 2).clamp(i16::MIN as i32, i16::MAX as i32) as i16
                })
                .collect();
            if tx
                .send(crate::transcribe::Cmd::RecordAll {
                    samples: mixed,
                    // Extensionless base: transcribe derives <base>.txt and
                    // <base>_synthesis.md from it, like Python's splitext.
                    base: thread_path.with_extension(""),
                })
                .is_err()
            {
                log::error!("transcribe channel closed; transcript not produced");
            }
        })
        .ok()?;
    log::info!("recording started -> {}", path.display());
    Some(Recording { stop_tx })
}

/// cpal mic stream at the device's native format; first channel only.
fn open_mic_stream(buf: Arc<Mutex<Vec<i16>>>, rate_out: Arc<Mutex<u32>>) -> Option<cpal::Stream> {
    let host = cpal::default_host();
    let device = host.default_input_device()?;
    let supported = device.default_input_config().ok()?;
    let rate = supported.sample_rate();
    let channels = supported.channels() as usize;
    *rate_out.lock().unwrap() = rate;
    let cfg: cpal::StreamConfig = supported.into();
    let stream = match supported.sample_format() {
        cpal::SampleFormat::I16 => device
            .build_input_stream(
                cfg,
                move |data: &[i16], _| {
                    if PAUSED.load(Ordering::Relaxed) {
                        return;
                    }
                    let mono: Vec<i16> = data.chunks(channels).map(|c| c[0]).collect();
                    store_rms(&mono);
                    buf.lock().unwrap().extend(mono);
                },
                |e| log::error!("mic stream: {e}"),
                None,
            )
            .ok()?,
        cpal::SampleFormat::F32 => device
            .build_input_stream(
                cfg,
                move |data: &[f32], _| {
                    if PAUSED.load(Ordering::Relaxed) {
                        return;
                    }
                    let mono: Vec<i16> = data
                        .chunks(channels)
                        .map(|c| (c[0] * 32767.0) as i16)
                        .collect();
                    store_rms(&mono);
                    buf.lock().unwrap().extend(mono);
                },
                |e| log::error!("mic stream: {e}"),
                None,
            )
            .ok()?,
        other => {
            log::error!("mic: unsupported format {other:?}");
            return None;
        }
    };
    stream.play().ok()?;
    Some(stream)
}

/// Raw RMS of the callback, stored for the widget LED (Python: 0.01 raw
/// threshold above room noise floor).
fn store_rms(mono: &[i16]) {
    if mono.is_empty() {
        return;
    }
    let sum: f64 = mono.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum / mono.len() as f64).sqrt() as f32 / 32768.0;
    MIC_RMS.store(rms.to_bits(), Ordering::Relaxed);
}

/// WASAPI loopback of the default render device, pulled until stop.
/// Loopback fires no events during silence, so the event wait is short.
fn loopback_loop(
    stop_rx: std::sync::mpsc::Receiver<()>,
    buf: &Mutex<Vec<i16>>,
    t0: std::time::Instant,
) -> Result<(), Box<dyn std::error::Error>> {
    wasapi::initialize_mta().ok()?;
    let mut client = wasapi::AudioClient::new_default_device_client(wasapi::Direction::Render)?;
    let format = wasapi::WaveFormat::new(32, 32, wasapi::SampleType::Float, 48_000, 2, None);
    let (_, min_time) = client.get_device_period()?;
    let mode = wasapi::StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: min_time,
    };
    client.initialize_client(&format, wasapi::Direction::Capture, mode, None)?;
    let event = client.set_get_eventhandle()?;
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;

    // Both streams live (mic opened in start(), loopback here): only now the
    // widget appears, so it never shows during device wake-up.
    log::info!("recording live in {} ms", t0.elapsed().as_millis());
    crate::status::rec_all();

    let mut queue: VecDeque<u8> = VecDeque::new();
    // Run until the explicit stop message or channel close (drop).
    while let Err(std::sync::mpsc::TryRecvError::Empty) = stop_rx.try_recv() {
        capture.read_from_device_to_deque(&mut queue)?;
        if !PAUSED.load(Ordering::Relaxed) {
            while queue.len() >= 8 {
                let frame: [u8; 8] = queue.drain(..8).collect::<Vec<u8>>().try_into().unwrap();
                let l = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
                let r = f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
                buf.lock().unwrap().push(((l + r) * 16383.5) as i16);
            }
        } else {
            queue.clear();
        }
        // Short wait: loopback fires no events during silence.
        let _ = event.wait_for_event(100);
    }
    client.stop_stream()?;
    Ok(())
}

/// Interleave mic and loopback into one stereo WAV, padding the short side.
fn finalize(path: &PathBuf, mic: &Mutex<Vec<i16>>, sys: &Mutex<Vec<i16>>, mic_rate: u32) {
    let mic = mic.lock().unwrap().clone();
    let sys = crate::audio::resample(&sys.lock().unwrap(), 48_000);
    let len = mic.len().max(sys.len());
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: mic_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = match hound::WavWriter::create(path, spec) {
        Ok(w) => w,
        Err(e) => {
            log::error!("wav create {}: {e}", path.display());
            return;
        }
    };
    for i in 0..len {
        let m = mic.get(i).copied().unwrap_or(0);
        let s = sys.get(i).copied().unwrap_or(0);
        let _ = writer.write_sample(m);
        let _ = writer.write_sample(s);
    }
    let _ = writer.finalize();
    let secs = len as f64 / mic_rate as f64;
    log::info!("recording saved: {} ({secs:.1} s)", path.display());
}

fn local_stamp() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}
