// Fase 0 go/no-go spike: whisper.cpp (whisper-rs) vs faster-whisper-baseline.
// Baseline op deze machine: warm ~1.0 s voor 4.65 s audio, ~1.9 s voor 21 s.
// Gebruik: spike <model.bin> <audio.wav> [runs]
use std::time::Instant;

use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: spike <model.bin> <audio.wav> [runs]");
        std::process::exit(2);
    }
    let model_path = &args[1];
    let wav_path = &args[2];
    let runs: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1);

    let mut reader = hound::WavReader::open(wav_path).expect("wav open failed");
    let spec = reader.spec();
    let sample_rate = spec.sample_rate;
    let channels = spec.channels as usize;
    assert_eq!(sample_rate, 16_000, "spike expects 16 kHz WAV");
    let samples_i16: Vec<i16> = reader
        .samples::<i16>()
        .collect::<Result<_, _>>()
        .expect("wav read failed");
    let mono: Vec<f32> = if channels > 1 {
        samples_i16
            .chunks(channels)
            .map(|c| {
                c.iter().map(|&s| s as i32).sum::<i32>() / channels as i32
            })
            .map(|v| v as f32 / 32768.0)
            .collect()
    } else {
        samples_i16.iter().map(|&s| s as f32 / 32768.0).collect()
    };
    let dur_s = mono.len() as f64 / 16_000.0;
    println!(
        "audio: {:.2} s ({} samples, {} ch)",
        dur_s,
        mono.len(),
        channels
    );

    let t_load = Instant::now();
    let ctx = WhisperContext::new_with_params(model_path, WhisperContextParameters::default())
        .expect("model load failed");
    println!("model load: {} ms", t_load.elapsed().as_millis());

    let threads = std::thread::available_parallelism()
        .map(|n| n.get() as i32)
        .unwrap_or(8);
    for run in 1..=runs {
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_n_threads(threads);
        params.set_language(Some("auto"));
        params.set_print_progress(false);
        params.set_print_special(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        let mut state = ctx.create_state().expect("state creation failed");
        let t0 = Instant::now();
        state.full(params, &mono).expect("transcription failed");
        let ms = t0.elapsed().as_millis();
        let mut text = String::new();
        let n = state.full_n_segments();
        for i in 0..n {
            if let Some(seg) = state.get_segment(i) {
                if let Ok(t) = seg.to_str_lossy() {
                    text.push_str(&t);
                }
            }
        }
        println!(
            "run {}: transcribe {} ms ({:.2}x realtime) -> {}",
            run,
            ms,
            dur_s / (ms as f64 / 1000.0),
            text.trim()
        );
    }
}
