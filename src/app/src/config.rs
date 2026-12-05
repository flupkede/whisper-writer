use std::env;
use std::fs;
use std::path::PathBuf;

pub const TARGET_SAMPLE_RATE: u32 = 16_000;

pub fn model_path() -> PathBuf {
    if let Some(p) = env::var_os("RUST_APP_MODEL") {
        return PathBuf::from(p);
    }
    match model_choice().as_str() {
        "f16" => PathBuf::from(r"C:\WorkArea\AI\models\whisper\ggml-large-v3-turbo.bin"),
        _ => PathBuf::from(r"C:\WorkArea\AI\models\whisper\ggml-large-v3-turbo-q5_0.bin"),
    }
}

/// Choice files sit next to the exe so the install is self-contained.
fn exe_choice_file(name: &str) -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(name)))
        .unwrap_or_else(|| PathBuf::from(format!(r"C:\Users\develterf\.local\bin\{name}")))
}

pub fn model_choice_file() -> PathBuf {
    exe_choice_file("whisper-model.choice")
}

/// "f16" or "q5"; anything unreadable falls back to q5.
pub fn model_choice() -> String {
    fs::read_to_string(model_choice_file())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| s == "f16" || s == "q5")
        .unwrap_or_else(|| "q5".into())
}

pub fn set_model_choice(choice: &str) {
    let _ = fs::write(model_choice_file(), choice);
}

/// (tray id, label, choice) for the model picker.
pub fn model_options() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        ("model_q5", "large-v3-turbo q5_0 (snel)", "q5"),
        ("model_f16", "large-v3-turbo f16 (kwaliteit)", "f16"),
    ]
}

pub fn replacements_path() -> PathBuf {
    PathBuf::from(r"C:\WorkArea\AI\whisper-writer\replacements.txt")
}

pub fn config_yaml_path() -> PathBuf {
    PathBuf::from(r"C:\WorkArea\AI\whisper-writer\config.yaml")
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

/// Bifrost (OpenAI-compatible) synthesis endpoint settings, overridable
/// from config.yaml (synthesis_base_url / synthesis_model /
/// synthesis_key_env); defaults match the current Bifrost qwen.
pub fn bifrost_base_url() -> String {
    scan_yaml_key("synthesis_base_url")
        .unwrap_or_else(|| "https://bifrost.ml2grow.cloud/openai/v1".into())
}

pub fn bifrost_model() -> String {
    // Tray choice wins; else config.yaml override; else the default.
    let file = exe_choice_file("synthesis-model.choice");
    if let Ok(c) = fs::read_to_string(&file) {
        let c = c.trim().to_string();
        if synthesis_options().iter().any(|(_, _, ch)| *ch == c) {
            return c;
        }
    }
    scan_yaml_key("synthesis_model").unwrap_or_else(|| "qwen/qwen3.8-27b".into())
}

pub fn set_synthesis_model(choice: &str) {
    let _ = fs::write(exe_choice_file("synthesis-model.choice"), choice);
}

/// (tray id, label, choice) for the synthesis-model picker.
pub fn synthesis_options() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        ("syn_qwen", "Qwen3.8 27B (Bifrost)", "qwen/qwen3.8-27b"),
        ("syn_glm", "GLM-5.3 (Bifrost)", "zai/glm-5.3"),
        (
            "syn_glm_flash",
            "GLM-5.3 Flash (snel, Bifrost)",
            "zai/glm-5.3-flash",
        ),
    ]
}

pub fn bifrost_key_env() -> String {
    scan_yaml_key("synthesis_key_env").unwrap_or_else(|| "BIFROST_API_KEY".into())
}

/// LLM dictation cleanup on/off, tray-toggleable at runtime
/// (cleanup.choice); config.yaml `cleanup_enabled` is the baseline and
/// absence means on.
pub fn cleanup_enabled() -> bool {
    fs::read_to_string(exe_choice_file("cleanup.choice"))
        .ok()
        .map(|s| s.trim().to_lowercase())
        .and_then(|v| match v.as_str() {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        })
        .unwrap_or_else(|| {
            scan_yaml_key("cleanup_enabled")
                .map(|v| !matches!(v.as_str(), "false" | "off" | "0"))
                .unwrap_or(true)
        })
}

pub fn set_cleanup_enabled(on: bool) {
    let v = if on { "on" } else { "off" };
    let _ = fs::write(exe_choice_file("cleanup.choice"), v);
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
