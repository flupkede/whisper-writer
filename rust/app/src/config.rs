use std::env;
use std::fs;
use std::path::PathBuf;

pub const TARGET_SAMPLE_RATE: u32 = 16_000;

pub fn model_path() -> PathBuf {
    env::var_os("RUST_APP_MODEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\WorkArea\AI\models\whisper\ggml-large-v3-turbo.bin"))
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

/// activation_key from the Python app's config.yaml; the key name is unique
/// in that file, so a line scan is enough (no YAML dependency).
pub fn activation_key() -> String {
    fs::read_to_string(config_yaml_path())
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|l| l.trim_start().starts_with("activation_key:"))
                .map(|l| {
                    l.split(':')
                        .nth(1)
                        .unwrap_or("")
                        .trim()
                        .trim_matches('"')
                        .to_lowercase()
                })
        })
        .filter(|k| !k.is_empty())
        .unwrap_or_else(|| "f9".into())
}
