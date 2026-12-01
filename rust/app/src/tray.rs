use std::sync::Arc;

use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const ICON_RGBA: &[u8] = include_bytes!("icon.rgba");

/// Build the tray (must be created on the thread that pumps messages).
/// `on_record` fires when the record menu item is clicked.
pub fn build(model: &str, on_record: Arc<dyn Fn() + Send + Sync>) -> TrayIcon {
    let icon = Icon::from_rgba(ICON_RGBA.to_vec(), 32, 32).expect("icon.rgba");
    let menu = Menu::new();
    let title = MenuItem::with_id("title", "Whisper", false, None);
    let model_item = MenuItem::with_id("model", format!("Model: {model}"), false, None);
    let dictation = MenuItem::with_id("dictation", "Dicteren: F9 ingedrukt houden", false, None);
    let record = MenuItem::with_id("record", "Opname starten/stoppen (F6)", true, None);
    let quit = MenuItem::with_id("quit", "Whisper afsluiten", true, None);
    let record_id = record.id().clone();
    let quit_id = quit.id().clone();
    menu.append_items(&[&title, &model_item, &dictation, &record, &quit])
        .expect("menu");

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Whisper - F9 dicteren, F6 opname")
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
            }
        })
        .expect("tray thread");

    tray
}
