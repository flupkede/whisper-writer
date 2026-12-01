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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    setup_logging()?;
    // Panics in any thread otherwise vanish (stderr has no console under
    // Start-Process); route them into the log file so crashes leave a trace.
    std::panic::set_hook(Box::new(|info| {
        log::error!("panic: {info}");
    }));
    force_vk_device(config::vk_device());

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

    // Created on this thread; its messages are dispatched by the pump below.
    let _tray = tray::build(&config::model_display_name(), toggle.clone());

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
