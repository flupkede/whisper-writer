use std::path::PathBuf;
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
    let text = typist::apply_replacements(text.trim(), replacements);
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

/// Ask the claude CLI (print mode) for a synthesis, written next to the
/// WAV — the Python record-all behaviour. Runs detached: the transcribe
/// loop must not wait up to 5 minutes for the CLI.
fn spawn_synthesis(base: &std::path::Path, transcript: &str) {
    const SYNTHESIS_PROMPT: &str = "The text below is a transcript of a recorded conversation or audio. Write a concise synthesis: main points, decisions and action items. Answer in the language of the transcript.\n\nTranscript:\n";
    // Python named it <base>_synthesis.md; keep that exact name.
    let mut os = base.as_os_str().to_os_string();
    os.push("_synthesis.md");
    let md_path = std::path::PathBuf::from(os);
    let input = format!("{SYNTHESIS_PROMPT}{transcript}");
    std::thread::Builder::new()
        .name("synthesis".into())
        .spawn(move || match run_claude(&input) {
            Ok(out) => {
                if let Err(e) = std::fs::write(&md_path, out.trim()) {
                    log::error!("synthesis write {}: {e}", md_path.display());
                } else {
                    log::info!("synthesis written: {}", md_path.display());
                }
            }
            Err(e) => log::error!("claude synthesis failed: {e}"),
        })
        .ok();
}

fn run_claude(input: &str) -> Result<String, String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("cmd")
        .args(["/C", "claude", "-p", "--model", "haiku"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("claude CLI not found: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("claude wait: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "claude exit {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(200)
                .collect::<String>()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
