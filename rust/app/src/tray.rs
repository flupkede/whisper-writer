use std::sync::Arc;

use tray_icon::menu::{CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const ICON_RGBA: &[u8] = include_bytes!("icon.rgba");

/// Build the tray (must be created on the thread that pumps messages).
/// `on_record` fires on the record item; `on_model(choice)` on a model
/// check item. CheckMenuItems auto-toggle natively on click.
pub fn build(
    on_record: Arc<dyn Fn() + Send + Sync>,
    on_model: Arc<dyn Fn(&str) + Send + Sync>,
) -> TrayIcon {
    let icon = Icon::from_rgba(ICON_RGBA.to_vec(), 32, 32).expect("icon.rgba");
    let menu = Menu::new();
    let title = MenuItem::with_id("title", "Whisper", false, None);
    let dictation = MenuItem::with_id("dictation", "Dictate: hold F9", false, None);
    let record = MenuItem::with_id("record", "Start/stop recording (F6)", true, None);
    let quit = MenuItem::with_id("quit", "Quit Whisper", true, None);

    let current = crate::config::model_choice();
    let model_items: Vec<CheckMenuItem> = crate::config::model_options()
        .into_iter()
        .map(|(id, label, choice)| {
            CheckMenuItem::with_id(id, label, true, choice == current, None)
        })
        .collect();
    let model_refs: Vec<&dyn IsMenuItem> = model_items.iter().map(|i| i as &dyn IsMenuItem).collect();

    let record_id = record.id().clone();
    let quit_id = quit.id().clone();
    let model_ids: Vec<_> = model_items.iter().map(|i| i.id().clone()).collect();
    let choices: Vec<String> = crate::config::model_options()
        .into_iter()
        .map(|(_, _, c)| c.to_string())
        .collect();
    menu.append_items(&[&title, &dictation, &record])
        .expect("menu");
    menu.append_items(&model_refs).expect("menu");
    menu.append_items(&[&quit]).expect("menu");

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Whisper - F9 dictate, F6 record")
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
                if let Some(i) = model_ids.iter().position(|id| *id == ev.id) {
                    on_model(&choices[i]);
                }
            }
        })
        .expect("tray thread");

    tray
}
