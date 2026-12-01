use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use crate::config::{self, TARGET_SAMPLE_RATE};
use crate::typist;

pub enum Cmd {
    Audio(Vec<i16>),
    /// Drop the model to free VRAM; the next Audio reloads it.
    Unload,
}

/// Epoch seconds of the last transcription; 0 = never used since start.
pub static LAST_USE: AtomicU64 = AtomicU64::new(0);

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn run(rx: Receiver<Cmd>) {
    let path = config::model_path();

    let mut typer = match typist::Typer::new() {
        Ok(t) => t,
        Err(e) => {
            log::error!("typer init failed: {e}");
            return;
        }
    };
    let replacements = typist::load_replacements();
    log::info!("{} replacements loaded", replacements.len());

    let mut ctx: Option<WhisperContext> = None;
    // Load eagerly at startup: the app is expected to be resident, the
    // idle timer counts from startup, not from the first dictation.
    let t0 = Instant::now();
    match WhisperContext::new_with_params(
        path.to_string_lossy().as_ref(),
        WhisperContextParameters::default(),
    ) {
        Ok(c) => {
            log::info!("model loaded in {} ms", t0.elapsed().as_millis());
            ctx = Some(c);
        }
        Err(e) => log::error!("model load failed: {e}"),
    }
    LAST_USE.store(now_secs(), Ordering::Relaxed);
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Unload => {
                if let Some(c) = ctx.take() {
                    drop(c);
                    log::info!("model unloaded (idle), VRAM freed");
                }
            }
            Cmd::Audio(samples) => {
                if ctx.is_none() {
                    let t0 = Instant::now();
                    match WhisperContext::new_with_params(
                        path.to_string_lossy().as_ref(),
                        WhisperContextParameters::default(),
                    ) {
                        Ok(c) => {
                            log::info!("model reloaded in {} ms", t0.elapsed().as_millis());
                            ctx = Some(c);
                        }
                        Err(e) => {
                            log::error!("model load failed: {e}");
                            continue;
                        }
                    }
                }
                transcribe_one(
                    ctx.as_ref().unwrap(),
                    &samples,
                    &mut typer,
                    &replacements,
                );
                LAST_USE.store(now_secs(), Ordering::Relaxed);
            }
        }
    }
}

fn transcribe_one(
    ctx: &WhisperContext,
    samples: &[i16],
    typer: &mut typist::Typer,
    replacements: &[(String, String)],
) {
    if samples.len() < TARGET_SAMPLE_RATE as usize / 2 {
        log::info!("{} samples: too short, skipped", samples.len());
        return;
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
            return;
        }
    };
    let t1 = Instant::now();
    if let Err(e) = state.full(params, &audio) {
        log::error!("transcribe: {e}");
        return;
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
    let text = typist::apply_replacements(text.trim(), replacements);
    log::info!("transcribed in {ms} ms: {text}");
    if !text.is_empty() {
        if let Err(e) = typer.type_text(&text) {
            log::error!("type: {e}");
        }
    }
}
