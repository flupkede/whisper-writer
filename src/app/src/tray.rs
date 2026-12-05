use std::cell::RefCell;
use std::sync::Arc;

use tray_icon::menu::{CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const ICON_RGBA: &[u8] = include_bytes!("icon.rgba");

thread_local! {
    // TrayIcon and MenuItem are Rc-based (main-thread only); the control
    // window's wnd_proc runs on the main thread, so a thread_local is the
    // way to reach them from there.
    static TRAY: RefCell<Option<(TrayIcon, MenuItem)>> = const { RefCell::new(None) };
}

/// Red recording dot, generated in code: no second asset needed.
fn recording_icon() -> Icon {
    const S: usize = 32;
    let mut rgba = vec![0u8; S * S * 4];
    let (cx, cy, r) = (15.5f32, 15.5f32, 11.0f32);
    for y in 0..S {
        for x in 0..S {
            let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
            let a = ((r + 0.5 - d).clamp(0.0, 1.0) * 255.0) as u8;
            let i = (y * S + x) * 4;
            rgba[i] = 0xE8;
            rgba[i + 1] = 0x2B;
            rgba[i + 2] = 0x2B;
            rgba[i + 3] = a;
        }
    }
    Icon::from_rgba(rgba, S as u32, S as u32).expect("recording icon")
}

/// Swap the tray icon and record-item label while a recording is active.
/// Must be called on the main (pump) thread — via the control window.
pub fn set_recording(active: bool) {
    TRAY.with_borrow(|t| {
        if let Some((tray, record)) = t {
            let icon = if active {
                recording_icon()
            } else {
                Icon::from_rgba(ICON_RGBA.to_vec(), 32, 32).expect("icon.rgba")
            };
            let _ = tray.set_icon(Some(icon));
            record.set_text(if active {
                "Recording... (F6 to stop)"
            } else {
                "Start/stop recording (F6)"
            });
        }
    });
}

/// Post a recording-state change to the main thread's control window.
pub fn notify_recording(active: bool) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
    if let Some(&h) = CTL_HWND.get() {
        unsafe {
            PostMessageW(h as HWND, WM_APP + 3, active as usize, 0);
        }
    }
}

/// Post a tooltip refresh to the main thread's control window.
pub fn notify_model_change() {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
    if let Some(&h) = CTL_HWND.get() {
        unsafe {
            PostMessageW(h as HWND, WM_APP + 4, 0, 0);
        }
    }
}

static CTL_HWND: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// Hidden message-only window on the main thread: the only safe place to
/// touch the Rc-based tray objects. Returns after the window exists.
pub fn create_ctl_window() {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassW, HWND_MESSAGE, WM_APP, WNDCLASSW, WS_POPUP,
    };

    unsafe extern "system" fn ctl_proc(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> isize {
        if msg == WM_APP + 3 {
            set_recording(wp != 0);
            return 0;
        }
        if msg == WM_APP + 4 {
            update_tooltip();
            return 0;
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// Refresh the tray tooltip after a model switch; runs on the pump
    /// thread where the Rc-based tray is touchable.
    fn update_tooltip() {
        TRAY.with_borrow(|t| {
            if let Some((tray, _)) = t {
                let _ = tray.set_tooltip(Some(format!(
                    "Whisper - {} | F9 dictate, F6 record",
                    crate::config::model_display_name()
                )));
            }
        });
    }

    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class_name: Vec<u16> = "WhisperCtl\0".encode_utf16().collect();
        let class = WNDCLASSW {
            lpfnWndProc: Some(ctl_proc),
            hInstance: hinst,
            lpszClassName: class_name.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            HWND_MESSAGE as _,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if !hwnd.is_null() {
            let _ = CTL_HWND.set(hwnd as usize);
        }
    }
}

/// Build the tray (must be created on the thread that pumps messages).
/// `on_record` fires on the record item; `on_model(choice)` on a model
/// check item; `on_cleanup` on the cleanup check item. CheckMenuItems
/// auto-toggle natively on click. The TrayIcon
/// is stored in the thread_local TRAY for later set_recording calls.
pub fn build(
    on_record: Arc<dyn Fn() + Send + Sync>,
    on_model: Arc<dyn Fn(&str) + Send + Sync>,
    on_synthesis: Arc<dyn Fn(&str) + Send + Sync>,
    on_cleanup: Arc<dyn Fn() + Send + Sync>,
) {
    let icon = Icon::from_rgba(ICON_RGBA.to_vec(), 32, 32).expect("icon.rgba");
    let menu = Menu::new();
    let title = MenuItem::with_id("title", "Whisper", false, None);
    let dictation = MenuItem::with_id("dictation", "Dictate: hold F9", false, None);
    let record = MenuItem::with_id("record", "Start/stop recording (F6)", true, None);
    let cleanup = CheckMenuItem::with_id(
        "cleanup",
        "LLM-cleanup dictations",
        true,
        crate::config::cleanup_enabled(),
        None,
    );
    let quit = MenuItem::with_id("quit", "Quit Whisper", true, None);

    let current = crate::config::model_choice();
    let model_items: Vec<CheckMenuItem> = crate::config::model_options()
        .into_iter()
        .map(|(id, label, choice)| CheckMenuItem::with_id(id, label, true, choice == current, None))
        .collect();
    let model_refs: Vec<&dyn IsMenuItem> =
        model_items.iter().map(|i| i as &dyn IsMenuItem).collect();

    let record_id = record.id().clone();
    let cleanup_id = cleanup.id().clone();
    let quit_id = quit.id().clone();
    let model_ids: Vec<_> = model_items.iter().map(|i| i.id().clone()).collect();
    let choices: Vec<String> = crate::config::model_options()
        .into_iter()
        .map(|(_, _, c)| c.to_string())
        .collect();

    // Model ▸ Whisper and ▸ Synthesis pickers.
    let audio_menu = tray_icon::menu::Submenu::new("Model", true);
    let model_menu = tray_icon::menu::Submenu::new("Whisper", true);
    let syn_menu = tray_icon::menu::Submenu::new("Synthesis", true);
    let syn_current = crate::config::bifrost_model();
    let syn_items: Vec<CheckMenuItem> = crate::config::synthesis_options()
        .into_iter()
        .map(|(id, label, choice)| {
            CheckMenuItem::with_id(id, label, true, choice == syn_current, None)
        })
        .collect();
    let syn_refs: Vec<&dyn IsMenuItem> = syn_items.iter().map(|i| i as &dyn IsMenuItem).collect();
    syn_menu.append_items(&syn_refs).expect("menu");
    model_menu.append_items(&model_refs).expect("menu");
    audio_menu.append(&model_menu).expect("menu");
    audio_menu.append(&syn_menu).expect("menu");
    let syn_ids: Vec<_> = syn_items.iter().map(|i| i.id().clone()).collect();
    let syn_choices: Vec<String> = crate::config::synthesis_options()
        .into_iter()
        .map(|(_, _, c)| c.to_string())
        .collect();

    menu.append_items(&[&title, &dictation, &record, &cleanup])
        .expect("menu");
    menu.append(&audio_menu).expect("menu");
    menu.append_items(&[&quit]).expect("menu");

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(format!(
            "Whisper - {} | F9 dictate, F6 record",
            crate::config::model_display_name()
        ))
        .with_icon(icon)
        .build()
        .expect("tray icon");

    std::thread::Builder::new()
        .name("tray-menu".into())
        .spawn(move || {
            for ev in MenuEvent::receiver() {
                if ev.id == quit_id {
                    log::info!("quit requested from tray");
                    std::process::exit(0);
                }
                if ev.id == record_id {
                    on_record();
                }
                if ev.id == cleanup_id {
                    on_cleanup();
                }
                if let Some(i) = model_ids.iter().position(|id| *id == ev.id) {
                    on_model(&choices[i]);
                }
                if let Some(i) = syn_ids.iter().position(|id| *id == ev.id) {
                    on_synthesis(&syn_choices[i]);
                }
            }
        })
        .expect("tray thread");

    TRAY.with_borrow_mut(|t| *t = Some((tray, record)));
}
