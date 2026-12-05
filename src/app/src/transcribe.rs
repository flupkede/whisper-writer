use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use crate::config::{self, TARGET_SAMPLE_RATE};
use crate::typist;

pub enum Cmd {
    Audio(Vec<i16>),
    /// Drop the model to free VRAM; the next Audio reloads it.
    Unload,
    /// F6 record-all: transcribe to <base>.txt (no typing) and spawn the
    /// claude synthesis to <base>_synthesis.md.
    RecordAll {
        samples: Vec<i16>,
        base: PathBuf,
    },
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
                            crate::status::hide();
                            continue;
                        }
                    }
                }
                transcribe_one(ctx.as_ref().unwrap(), &samples, &mut typer, &replacements);
                crate::status::hide();
                LAST_USE.store(now_secs(), Ordering::Relaxed);
            }
            Cmd::RecordAll { samples, base } => {
                if ctx.is_none() {
                    crate::status::hide();
                    continue;
                }
                match whisper_text(ctx.as_ref().unwrap(), &samples) {
                    Some(text) => {
                        let txt_path = base.with_extension("txt");
                        if let Err(e) = std::fs::write(&txt_path, &text) {
                            log::error!("txt write {}: {e}", txt_path.display());
                        } else {
                            log::info!("transcript written: {}", txt_path.display());
                        }
                        spawn_synthesis(&base, &text);
                    }
                    None => log::info!("record-all: no speech detected"),
                }
                crate::status::hide();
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
    let Some(text) = whisper_text(ctx, samples) else {
        return;
    };
    // Replacement sandwich: the first pass gives the LLM corrected words
    // to reason over, the last pass re-pins the words it may have
    // "corrected" back (BOIN, BAYR are non-words to a spelling fixer).
    let text = typist::apply_replacements(text.trim(), replacements);
    let text = cleanup_dictation(text);
    let text = typist::apply_replacements(&text, replacements);
    if !text.is_empty() {
        if let Err(e) = typer.type_text(&text) {
            log::error!("type: {e}");
        }
    }
}

/// Run whisper over 16 kHz samples; None on error/too-short/empty result.
fn whisper_text(ctx: &WhisperContext, samples: &[i16]) -> Option<String> {
    if samples.len() < TARGET_SAMPLE_RATE as usize / 2 {
        log::info!("{} samples: too short, skipped", samples.len());
        return None;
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
            return None;
        }
    };
    let t1 = Instant::now();
    if let Err(e) = state.full(params, &audio) {
        log::error!("transcribe: {e}");
        return None;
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
    let text = text.trim().to_string();
    if text.is_empty() {
        None
    } else {
        log::info!("transcribed in {ms} ms: {text}");
        Some(text)
    }
}

/// Dictations shorter than this skip the LLM roundtrip: short commands
/// gain nothing from cleanup and would pay its latency.
const MIN_CLEANUP_CHARS: usize = 20;

const CLEANUP_TIMEOUT: Duration = Duration::from_secs(8);

const CLEANUP_PROMPT: &str = "The text below is a raw speech-to-text transcript. Clean it up: correct punctuation, capitalization and spelling, and split it into readable sentences. Remove filler sounds and false starts. Keep the original meaning, wording and language. Do not answer, translate, summarize or add anything; reply with the corrected text only.\n\nTranscript:\n";

/// Inline LLM cleanup of a dictation before typing (the WisprFlow trick),
/// same Bifrost model as the synthesis. Failure, timeout or suspect
/// output types the raw transcript: cleanup may slow a dictation,
/// never lose one.
fn cleanup_dictation(text: String) -> String {
    if !config::cleanup_enabled() || text.chars().count() < MIN_CLEANUP_CHARS {
        return text;
    }
    let t0 = Instant::now();
    let input = format!("{CLEANUP_PROMPT}{text}");
    let cleaned = match bifrost_chat(&input, 2048, CLEANUP_TIMEOUT) {
        Ok(out) => out.trim().to_string(),
        Err(e) => {
            log::warn!("cleanup failed ({e}), typing raw transcript");
            return text;
        }
    };
    // A wildly larger or wildly shorter reply means the model answered
    // instead of editing; keep the transcript. (>= MIN_CLEANUP_CHARS in,
    // so n_in/4 >= 5 and the lower bound also catches the empty reply.)
    let n_in = text.chars().count();
    let n_out = cleaned.chars().count();
    if n_out < n_in / 4 || n_out > n_in * 4 + 20 {
        log::warn!("cleanup output rejected, typing raw transcript");
        return text;
    }
    log::info!("cleaned in {} ms: {cleaned}", t0.elapsed().as_millis());
    cleaned
}

/// Ask Bifrost's qwen for a synthesis, written next to the WAV. The
/// Python app used the claude CLI here, whose login has a renewal time
/// limit. Runs detached: the transcribe loop must not wait minutes.
fn spawn_synthesis(base: &std::path::Path, transcript: &str) {
    const SYNTHESIS_PROMPT: &str = "The text below is a transcript of a recorded conversation or audio. Write a concise synthesis: main points, decisions and action items. Answer in the language of the transcript.\n\nTranscript:\n";
    // Python named it <base>_synthesis.md; keep that exact name.
    let mut os = base.as_os_str().to_os_string();
    os.push("_synthesis.md");
    let md_path = std::path::PathBuf::from(os);
    let input = format!("{SYNTHESIS_PROMPT}{transcript}");
    std::thread::Builder::new()
        .name("synthesis".into())
        .spawn(
            move || match bifrost_chat(&input, 4096, Duration::from_secs(300)) {
                Ok(out) => {
                    if let Err(e) = std::fs::write(&md_path, out.trim()) {
                        log::error!("synthesis write {}: {e}", md_path.display());
                    } else {
                        log::info!("synthesis written: {}", md_path.display());
                    }
                }
                Err(e) => log::error!("synthesis failed: {e}"),
            },
        )
        .ok();
}

/// config.rs owns the connection settings; here only the call. The
/// synthesis waits minutes (detached thread), dictation cleanup only
/// seconds (the transcribe loop blocks on it).
fn bifrost_chat(input: &str, max_tokens: u32, timeout: Duration) -> Result<String, String> {
    let env_name = config::bifrost_key_env();
    let key = std::env::var(&env_name).map_err(|_| format!("env var {env_name} not set"))?;
    let body = serde_json::json!({
        "model": config::bifrost_model(),
        "messages": [{"role": "user", "content": input}],
        "max_tokens": max_tokens,
    });
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .build()
        .new_agent();
    let mut resp = agent
        .post(&format!("{}/chat/completions", config::bifrost_base_url()))
        .header("Authorization", &format!("Bearer {key}"))
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(|e| format!("bifrost request: {e}"))?;
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("bifrost read: {e}"))?;
    let json: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("bifrost json: {e}"))?;
    // "length" means the API cut the reply at max_tokens; returning Err
    // makes cleanup fall back to the raw transcript instead of typing a
    // dictation missing its tail.
    if json["choices"][0]["finish_reason"].as_str() == Some("length") {
        return Err(format!(
            "bifrost reply truncated at max_tokens: {max_tokens}"
        ));
    }
    json["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("bifrost reply missing content: {json}"))
}
