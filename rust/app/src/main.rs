// Windowless: no console window; all output goes to logs/rust.log.
#![windows_subsystem = "windows"]

mod audio;
mod config;
mod hotkey;
mod recorder;
mod transcribe;
mod tray;
mod typist;

use std::sync::mpsc;
use std::sync::Arc;
use std::thread;

use global_hotkey::{GlobalHotKeyEvent, HotKeyState};

fn main() {
    // main returning Err exits code 1 with no output; log it instead.
    if let Err(e) = run() {
        log::error!("fatal: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    setup_logging()?;
    // Panics in any thread otherwise vanish (stderr has no console under
    // Start-Process); route them into the log file so crashes leave a trace.
    std::panic::set_hook(Box::new(|info| {
        log::error!("panic: {info}");
    }));
    force_vk_device(config::vk_device());

    let key_spec = config::activation_key();
    let (cmd_tx, cmd_rx) = mpsc::channel::<audio::Cmd>();
    let (audio_tx, audio_rx) = mpsc::channel::<transcribe::Cmd>();
    let unload_tx = audio_tx.clone();
    let switch_tx = audio_tx.clone();
    thread::Builder::new()
        .name("audio".into())
        .spawn(move || audio::run(cmd_rx, audio_tx))?;
    thread::Builder::new()
        .name("transcribe".into())
        .spawn(move || transcribe::run(audio_rx))?;

    // Idle unload: drop the model after N minutes without a dictation so the
    // GPU keeps room for the other resident models (Ollama, llama-server).
    let idle_minutes = config::idle_unload_minutes();
    if idle_minutes > 0 {
        thread::Builder::new()
            .name("idle-unload".into())
            .spawn(move || loop {
                thread::sleep(std::time::Duration::from_secs(60));
                let last = transcribe::LAST_USE.load(std::sync::atomic::Ordering::Relaxed);
                if last == 0 {
                    continue;
                }
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                if now - last >= idle_minutes * 60 {
                    log::info!("idle > {idle_minutes} min: unloading model");
                    let _ = unload_tx.send(transcribe::Cmd::Unload);
                    transcribe::LAST_USE.store(0, std::sync::atomic::Ordering::Relaxed);
                }
            })?;
    }

    let manager = global_hotkey::GlobalHotKeyManager::new()?;
    let dictation_key = hotkey::parse(&key_spec)?;
    let record_key = hotkey::parse(&config::record_all_key())?;
    let dictation_id = dictation_key.id();
    let record_id = record_key.id();
    manager.register(dictation_key)?;
    manager.register(record_key)?;
    log::info!(
        "Whisper listening: '{key_spec}' dicteren, '{}' opname (tray om af te sluiten)",
        config::record_all_key()
    );

    // F6 record-all state, shared by the hotkey and tray-menu threads.
    // The menu label stays static: muda items are Rc-based and cannot be
    // relabeled from another thread.
    let rec_state = Arc::new(std::sync::Mutex::new(None::<recorder::Recording>));
    let toggle: Arc<dyn Fn() + Send + Sync> = {
        let state = rec_state.clone();
        Arc::new(move || {
            let mut s = state.lock().unwrap();
            if s.take().is_some() {
                log::info!("recording stop requested");
            } else if let Some(r) = recorder::start() {
                *s = Some(r);
                log::info!("recording active");
            } else {
                log::error!("recording failed to start");
            }
        })
    };

    // Model switch from the tray: persist the choice and drop the resident
    // model; the next dictation loads the selected one.
    let model_switch: Arc<dyn Fn(&str) + Send + Sync> = {
        let tx = switch_tx;
        Arc::new(move |choice: &str| {
            crate::config::set_model_choice(choice);
            log::info!("model choice -> {choice}; unloading current model");
            let _ = tx.send(transcribe::Cmd::Unload);
        })
    };

    // Created on this thread; its messages are dispatched by the pump below.
    let _tray = tray::build(toggle.clone(), model_switch);

    // The hotkey window belongs to this thread: WM_HOTKEY is only
    // dispatched while this thread pumps messages, so the mpsc receiver
    // lives on its own thread.
    thread::Builder::new()
        .name("hotkey-events".into())
        .spawn(move || {
            for ev in GlobalHotKeyEvent::receiver() {
                if ev.id() == dictation_id {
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
                } else if ev.id() == record_id && ev.state() == HotKeyState::Pressed {
                    toggle();
                }
            }
        })?;

    pump_windows_messages();
    Ok(())
}

/// GetMessageW loop; returns only on WM_QUIT or error.
fn pump_windows_messages() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, TranslateMessage, MSG,
    };
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        loop {
            let r = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
            if r <= 0 {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// ggml reads the device filter via CRT getenv, whose copy is snapshotted
/// at process start: std::env::set_var (SetEnvironmentVariableW) is NOT
/// seen by it. _putenv updates the CRT copy, the Win32 call keeps the
/// process block consistent.
fn force_vk_device(dev: &str) {
    use windows_sys::Win32::System::Environment::SetEnvironmentVariableW;

    let to_wide = |s: &str| {
        s.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let name = to_wide("GGML_VK_VISIBLE_DEVICES");
    let value = to_wide(dev);
    unsafe {
        SetEnvironmentVariableW(name.as_ptr(), value.as_ptr());
        extern "C" {
            fn _putenv(envstring: *const i8) -> i32;
        }
        let crt = std::ffi::CString::new(format!("GGML_VK_VISIBLE_DEVICES={dev}")).unwrap();
        _putenv(crt.as_ptr());
    }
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
