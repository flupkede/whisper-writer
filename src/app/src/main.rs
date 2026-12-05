// Windowless: no console window; all output goes to logs/rust.log.
#![windows_subsystem = "windows"]

mod audio;
mod config;
mod hotkey;
mod recorder;
mod status;
mod transcribe;
mod tray;
mod typist;

use std::sync::mpsc;
use std::sync::Arc;
use std::thread;

use global_hotkey::{GlobalHotKeyEvent, HotKeyState};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--watch" {
        if let Ok(pid) = args[2].parse::<u32>() {
            watch(pid);
        }
        return;
    }
    // main returning Err exits code 1 with no output; log it instead.
    if let Err(e) = run() {
        log::error!("fatal: {e}");
        std::process::exit(1);
    }
}

/// Resident supervisor: waits for the app process to die, then respawns it
/// via explorer.exe (normal I/O priority; Task Scheduler children inherit
/// Very Low I/O priority, which turns the model load into minutes). A clean
/// exit (tray Quit, code 0) is NOT respawned; any crash or kill is.
fn watch(pid: u32) {
    use windows_sys::Win32::Foundation::{CloseHandle, SYSTEMTIME, WAIT_OBJECT_0};
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, WaitForSingleObject,
    };

    const SYNCHRONIZE: u32 = 0x00100000;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const INFINITE: u32 = 0xFFFFFFFF;

    let exit_code = unsafe {
        let h = OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            -1 // died before we could watch it
        } else if WaitForSingleObject(h, INFINITE) == WAIT_OBJECT_0 {
            let mut code: u32 = 0;
            GetExitCodeProcess(h, &mut code);
            CloseHandle(h);
            code as i32
        } else {
            -1
        }
    };
    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    let stamp = format!(
        "{:02}/{:02}/{:04} {:02}:{:02}:{:02}",
        st.wDay, st.wMonth, st.wYear, st.wHour, st.wMinute, st.wSecond
    );
    let line = if exit_code == 0 {
        format!("{stamp} quit (clean exit)\r\n")
    } else {
        format!("{stamp} exit={exit_code}, respawning\r\n")
    };
    let mut log = config::log_path();
    log.set_file_name("whisper-exit.log");
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
    if exit_code != 0 {
        let exe = std::env::current_exe().unwrap_or_default();
        // Respawn the main app, not this watchdog copy.
        let main_exe = exe.with_file_name("whisper.exe");
        let target = if main_exe.exists() { main_exe } else { exe };
        let _ = std::process::Command::new("explorer.exe")
            .arg(target)
            .spawn();
    }
}

/// Spawn the watchdog child that keeps the app alive across crashes.
/// The child runs from a differently-named copy of this exe: an image-name
/// kill (the observed overnight failure mode) must not take the watchdog
/// down with the app.
fn spawn_watchdog() {
    if let Ok(exe) = std::env::current_exe() {
        let watch_exe = exe.with_file_name("whisper-watchdog.exe");
        if watch_exe != exe {
            let _ = std::fs::copy(&exe, &watch_exe);
        }
        let target = if watch_exe.exists() { watch_exe } else { exe };
        let _ = std::process::Command::new(target)
            .arg("--watch")
            .arg(std::process::id().to_string())
            .spawn();
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    if !acquire_single_instance() {
        return Ok(());
    }
    setup_logging()?;
    spawn_watchdog();
    status::spawn();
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
    let rec_tx = audio_tx.clone();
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
    // The menu label and tray icon are updated via the control window:
    // muda items are Rc-based and only touchable on the pump thread.
    let rec_state = Arc::new(std::sync::Mutex::new(None::<recorder::Recording>));
    let toggle: Arc<dyn Fn() + Send + Sync> = {
        let state = rec_state.clone();
        Arc::new(move || {
            let mut s = state.lock().unwrap();
            if s.take().is_some() {
                log::info!("recording stop requested");
                tray::notify_recording(false);
                status::trans_all();
            } else if let Some(r) = recorder::start(rec_tx.clone()) {
                *s = Some(r);
                log::info!("recording active");
                tray::notify_recording(true);
                // The widget itself appears from the record-all thread once
                // both streams are actually capturing.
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
            crate::tray::notify_model_change();
            let _ = tx.send(transcribe::Cmd::Unload);
        })
    };

    // Created on this thread; its messages are dispatched by the pump below.
    tray::create_ctl_window();
    status::set_stop_handler(toggle.clone());
    tray::build(
        toggle.clone(),
        model_switch,
        Arc::new(|choice: &str| {
            crate::config::set_synthesis_model(choice);
            log::info!("synthesis model -> {choice}");
        }),
        Arc::new(|| {
            let on = !crate::config::cleanup_enabled();
            crate::config::set_cleanup_enabled(on);
            log::info!("llm dictation cleanup -> {on}");
        }),
    );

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
                            status::transcribing();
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

/// Named mutex: a second instance would fail hotkey registration and exit 1,
/// which the watchdog would then respawn forever.
fn acquire_single_instance() -> bool {
    use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = "WhisperWriterSingleInstance\0".encode_utf16().collect();
    // The raw HANDLE is intentionally never closed: it must live as long
    // as the process (a raw pointer has no Drop, so nothing to forget).
    let _h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    unsafe { windows_sys::Win32::Foundation::GetLastError() != ERROR_ALREADY_EXISTS }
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
    // Local time: simplelog defaults to UTC, which read as an hour "in the
    // past" next to every other timestamp on this machine.
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    let cfg = simplelog::ConfigBuilder::new()
        .set_time_offset(offset)
        .build();
    simplelog::CombinedLogger::init(vec![
        simplelog::TermLogger::new(
            simplelog::LevelFilter::Info,
            cfg.clone(),
            simplelog::TerminalMode::Mixed,
            simplelog::ColorChoice::Auto,
        ),
        simplelog::WriteLogger::new(simplelog::LevelFilter::Info, cfg, file),
    ])?;
    Ok(())
}
