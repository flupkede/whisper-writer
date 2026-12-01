use std::sync::mpsc::Receiver;
use std::time::Instant;

use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use crate::config::{self, TARGET_SAMPLE_RATE};
use crate::typist;

pub fn run(rx: Receiver<Vec<i16>>) {
    let path = config::model_path();
    let t0 = Instant::now();
    let ctx = match WhisperContext::new_with_params(
        path.to_string_lossy().as_ref(),
        WhisperContextParameters::default(),
    ) {
        Ok(c) => c,
        Err(e) => {
            log::error!("model load failed: {e}");
            return;
        }
    };
    log::info!("model loaded in {} ms", t0.elapsed().as_millis());

    let mut typer = match typist::Typer::new() {
        Ok(t) => t,
        Err(e) => {
            log::error!("typer init failed: {e}");
            return;
        }
    };
    let replacements = typist::load_replacements();
    log::info!("{} replacements loaded", replacements.len());

    while let Ok(samples) = rx.recv() {
        if samples.len() < TARGET_SAMPLE_RATE as usize / 2 {
            log::info!("{} samples: too short, skipped", samples.len());
            continue;
        }
        let audio: Vec<f32> = samples.iter().map(|&s| s as f32 / 32768.0).collect();
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(Some("auto"));
        params.set_print_progress(false);
        params.set_print_special(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);

        let mut state = match ctx.create_state() {
            Ok(s) => s,
            Err(e) => {
                log::error!("state: {e}");
                continue;
            }
        };
        let t1 = Instant::now();
        if let Err(e) = state.full(params, &audio) {
            log::error!("transcribe: {e}");
            continue;
        }
        let ms = t1.elapsed().as_millis();

        let mut text = String::new();
        let n = state.full_n_segments();
        for i in 0..n {
            if let Some(seg) = state.get_segment(i) {
                if let Ok(s) = seg.to_str_lossy() {
                    text.push_str(&s);
                }
            }
        }
        let text = typist::apply_replacements(text.trim(), &replacements);
        log::info!("transcribed in {ms} ms: {text}");
        if !text.is_empty() {
            if let Err(e) = typer.type_text(&text) {
                log::error!("type: {e}");
            }
        }
    }
}
