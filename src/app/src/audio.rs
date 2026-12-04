use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::config::TARGET_SAMPLE_RATE;
use crate::transcribe;

pub enum Cmd {
    Start,
    Stop,
    /// Debug hook: emit the WAV's samples instead of recording.
    EmitWav(PathBuf),
}

pub fn run(cmd_rx: Receiver<Cmd>, out_tx: Sender<transcribe::Cmd>) {
    let host = cpal::default_host();
    let device = match host.default_input_device() {
        Some(d) => d,
        None => {
            log::error!("no default input device");
            return;
        }
    };
    let supported = match device.default_input_config() {
        Ok(c) => c,
        Err(e) => {
            log::error!("no input config: {e}");
            return;
        }
    };
    let rate = supported.sample_rate();
    let channels = supported.channels() as usize;
    log::info!(
        "input: {rate} Hz, {channels} ch, {:?}",
        supported.sample_format()
    );

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            Cmd::Start => {
                let t0 = std::time::Instant::now();
                let buf = Arc::new(Mutex::new(Vec::new()));
                let stream = match supported.sample_format() {
                    cpal::SampleFormat::I16 => build_i16(&device, &supported, buf.clone()),
                    cpal::SampleFormat::F32 => build_f32(&device, &supported, buf.clone()),
                    other => {
                        log::error!("unsupported sample format {other:?}");
                        continue;
                    }
                };
                let stream = match stream {
                    Ok(s) => s,
                    Err(e) => {
                        log::error!("open stream: {e}");
                        continue;
                    }
                };
                if let Err(e) = stream.play() {
                    log::error!("play: {e}");
                    continue;
                }
                // Capture is live: only NOW the Recording dialog appears, so
                // it never shows while init (device wake-up) is still running.
                log::info!("capture live in {} ms", t0.elapsed().as_millis());
                crate::status::recording();
                // Hold the stream open until the key is released.
                loop {
                    match cmd_rx.recv() {
                        Ok(Cmd::Stop) => break,
                        Ok(_) => {}
                        Err(_) => return,
                    }
                }
                drop(stream);
                let raw: Vec<i16> = buf.lock().unwrap().drain(..).collect();
                let mono: Vec<i16> = raw.chunks(channels.max(1)).map(|c| c[0]).collect();
                let samples = resample(&mono, rate);
                log::info!(
                    "captured {:.2} s @ {rate} Hz -> {} samples @ {TARGET_SAMPLE_RATE} Hz",
                    mono.len() as f64 / rate as f64,
                    samples.len()
                );
                let _ = out_tx.send(transcribe::Cmd::Audio(samples));
            }
            Cmd::Stop => log::debug!("stop without recording"),
            Cmd::EmitWav(path) => match read_wav(&path, channels.max(1)) {
                Some(samples) => {
                    log::info!("test wav {} -> {} samples", path.display(), samples.len());
                    let _ = out_tx.send(transcribe::Cmd::Audio(samples));
                }
                None => log::error!("test wav unreadable: {}", path.display()),
            },
        }
    }
}

fn build_i16(
    device: &cpal::Device,
    supported: &cpal::SupportedStreamConfig,
    buf: Arc<Mutex<Vec<i16>>>,
) -> Result<cpal::Stream, Box<dyn std::error::Error>> {
    let cfg: cpal::StreamConfig = (*supported).into();
    device
        .build_input_stream(
            cfg,
            move |data: &[i16], _| buf.lock().unwrap().extend_from_slice(data),
            |e| log::error!("stream: {e}"),
            None,
        )
        .map_err(Into::into)
}

fn build_f32(
    device: &cpal::Device,
    supported: &cpal::SupportedStreamConfig,
    buf: Arc<Mutex<Vec<i16>>>,
) -> Result<cpal::Stream, Box<dyn std::error::Error>> {
    let cfg: cpal::StreamConfig = (*supported).into();
    device
        .build_input_stream(
            cfg,
            move |data: &[f32], _| {
                buf.lock()
                    .unwrap()
                    .extend(data.iter().map(|&s| (s * 32767.0) as i16));
            },
            |e| log::error!("stream: {e}"),
            None,
        )
        .map_err(Into::into)
}

/// Linear-interpolation resample; whisper is robust to the small error.
pub(crate) fn resample(input: &[i16], from: u32) -> Vec<i16> {
    if from == TARGET_SAMPLE_RATE || input.is_empty() {
        return input.to_vec();
    }
    let from = f64::from(from);
    let to = f64::from(TARGET_SAMPLE_RATE);
    let step = from / to;
    let out_len = (input.len() as f64 / step) as usize;
    let mut out = Vec::with_capacity(out_len);
    let mut pos = 0.0f64;
    for _ in 0..out_len {
        let i = pos as usize;
        let frac = (pos - i as f64) as f32;
        let a = input[i] as f32;
        let b = input.get(i + 1).copied().unwrap_or(input[i]) as f32;
        out.push((a + (b - a) * frac) as i16);
        pos += step;
    }
    out
}

/// Debug-only path: read i16 PCM, first channel; the test WAVs are 16 kHz
/// mono so resampling is usually a no-op.
fn read_wav(path: &PathBuf, _channels: usize) -> Option<Vec<i16>> {
    let reader = hound::WavReader::open(path).ok()?;
    let spec = reader.spec();
    let samples: Vec<i16> = reader
        .into_samples::<i16>()
        .filter_map(Result::ok)
        .collect();
    let mono: Vec<i16> = samples
        .chunks(spec.channels as usize)
        .map(|c| c[0])
        .collect();
    Some(resample(&mono, spec.sample_rate))
}
