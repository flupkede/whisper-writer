mod audio;
mod config;
mod hotkey;
mod transcribe;
mod typist;

use std::sync::mpsc;
use std::thread;

use global_hotkey::{GlobalHotKeyEvent, HotKeyState};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    setup_logging()?;
    // Must be set before the first whisper use; ggml-vulkan reads it once.
    std::env::set_var("GGML_VK_VISIBLE_DEVICES", config::vk_device());

    let key_spec = config::activation_key();
    let (cmd_tx, cmd_rx) = mpsc::channel::<audio::Cmd>();
    let (audio_tx, audio_rx) = mpsc::channel::<Vec<i16>>();
    thread::Builder::new()
        .name("audio".into())
        .spawn(move || audio::run(cmd_rx, audio_tx))?;
    thread::Builder::new()
        .name("transcribe".into())
        .spawn(move || transcribe::run(audio_rx))?;

    let manager = global_hotkey::GlobalHotKeyManager::new()?;
    let hotkey = hotkey::parse(&key_spec)?;
    manager.register(hotkey)?;
    log::info!("ww-core listening on '{key_spec}' (Ctrl+C to quit)");

    for ev in GlobalHotKeyEvent::receiver() {
        match ev.state() {
            HotKeyState::Pressed => {
                let cmd = match config::test_wav() {
                    Some(path) => audio::Cmd::EmitWav(path),
                    None => audio::Cmd::Start,
                };
                let _ = cmd_tx.send(cmd);
            }
            HotKeyState::Released => {
                let _ = cmd_tx.send(audio::Cmd::Stop);
            }
        }
    }
    Ok(())
}

fn setup_logging() -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(config::log_path())?;
    simplelog::CombinedLogger::init(vec![
        simplelog::TermLogger::new(
            simplelog::LevelFilter::Info,
            simplelog::Config::default(),
            simplelog::TerminalMode::Mixed,
            simplelog::ColorChoice::Auto,
        ),
        simplelog::WriteLogger::new(
            simplelog::LevelFilter::Info,
            simplelog::Config::default(),
            file,
        ),
    ])?;
    Ok(())
}
