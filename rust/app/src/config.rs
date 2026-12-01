use std::env;
use std::fs;
use std::path::PathBuf;

pub const TARGET_SAMPLE_RATE: u32 = 16_000;

pub fn model_path() -> PathBuf {
    env::var_os("RUST_APP_MODEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\WorkArea\AI\models\whisper\ggml-large-v3-turbo-q5_0.bin"))
}

pub fn replacements_path() -> PathBuf {
    PathBuf::from(r"C:\WorkArea\AI\whisper-writer\replacements.txt")
}

pub fn config_yaml_path() -> PathBuf {
    PathBuf::from(r"C:\WorkArea\AI\whisper-writer\src\config.yaml")
}

pub fn log_path() -> PathBuf {
    PathBuf::from(r"C:\WorkArea\AI\whisper-writer\logs\rust.log")
}

/// Debug/test hook: when set, an F9 press transcribes this WAV instead of
/// recording from the mic.
pub fn test_wav() -> Option<PathBuf> {
    env::var_os("RUST_APP_TEST_WAV")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// ggml-vulkan enumerates devices in driver order: 0 is the Intel iGPU,
/// 1 the NVIDIA RTX 1000 Ada (spike benchmark: 16.7 s vs 1.9 s warm).
pub fn vk_device() -> &'static str {
    "1"
}

/// record_all_key from the Python app's config.yaml (F6 record-all toggle).
pub fn record_all_key() -> String {
    scan_yaml_key("record_all_key").unwrap_or_else(|| "f6".into())
}

/// activation_key from the Python app's config.yaml; the key name is unique
/// in that file, so a line scan is enough (no YAML dependency).
pub fn activation_key() -> String {
    scan_yaml_key("activation_key").unwrap_or_else(|| "f9".into())
}

fn scan_yaml_key(key: &str) -> Option<String> {
    let text = fs::read_to_string(config_yaml_path()).ok()?;
    let prefix = format!("{key}:");
    text.lines()
        .find(|l| l.trim_start().starts_with(&prefix))
        .map(|l| {
            l.split(':')
                .nth(1)
                .unwrap_or("")
                .trim()
                .trim_matches('"')
                .to_lowercase()
        })
        .filter(|v| !v.is_empty())
}

pub fn recordings_dir() -> PathBuf {
    env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Recordings"))
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\develterf\Recordings"))
}

/// Human-readable model name for the tray menu, from the model file stem.
pub fn model_display_name() -> String {
    let stem = model_path()
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".into());
    stem.strip_prefix("ggml-").unwrap_or(&stem).to_string()
}

/// model_options.local.idle_unload_minutes from config.yaml; 0 disables.
pub fn idle_unload_minutes() -> u64 {
    scan_yaml_key("idle_unload_minutes")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
}
