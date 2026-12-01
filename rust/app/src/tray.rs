use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const ICON_RGBA: &[u8] = include_bytes!("icon.rgba");

/// Build the tray icon and start its menu-event loop; the icon must be
/// created on the thread that later pumps Windows messages (main).
pub fn build() -> TrayIcon {
    let icon = Icon::from_rgba(ICON_RGBA.to_vec(), 32, 32).expect("icon.rgba");
    let menu = Menu::new();
    let quit = MenuItem::with_id("quit", "Quit ww-core", true, None);
    let quit_id = quit.id().clone();
    menu.append_items(&[&quit]).expect("menu");

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("ww-core - F9 push-to-talk")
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
            }
        })
        .expect("tray thread");

    tray
}
