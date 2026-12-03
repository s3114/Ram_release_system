#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder,
};

const MAIN_WINDOW_LABEL: &str = "main";
const MENU_OPEN_ID: &str = "open";
const MENU_QUIT_ID: &str = "quit";

static EXITING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayAction {
    OpenWindow,
    QuitApp,
}

fn parse_tray_menu_id(id: &str) -> Option<TrayAction> {
    match id {
        MENU_OPEN_ID => Some(TrayAction::OpenWindow),
        MENU_QUIT_ID => Some(TrayAction::QuitApp),
        _ => None,
    }
}

fn show_or_create_main_window(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = window.unminimize();
        window.show()?;
        window.set_focus()?;
        return Ok(());
    }

    WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()))
        .title("RAM Release")
        .inner_size(820.0, 620.0)
        .resizable(true)
        .build()?;

    Ok(())
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let open_item = MenuItem::with_id(app, MENU_OPEN_ID, "開く", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, MENU_QUIT_ID, "終了", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open_item, &quit_item])?;

    let mut builder = TrayIconBuilder::with_id("main-tray")
        .menu(&menu)
        .tooltip("RAM Release")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            if let Some(action) = parse_tray_menu_id(event.id().as_ref()) {
                match action {
                    TrayAction::OpenWindow => {
                        if let Err(err) = show_or_create_main_window(app) {
                            eprintln!("failed to open main window: {err}");
                        }
                    }
                    TrayAction::QuitApp => {
                        EXITING.store(true, Ordering::Release);
                        app.exit(0);
                    }
                }
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                if let Err(err) = show_or_create_main_window(tray.app_handle()) {
                    eprintln!("failed to open main window from tray click: {err}");
                }
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app)?;
    Ok(())
}

fn run() -> tauri::Result<()> {
    let app = tauri::Builder::default()
        .setup(|app| {
            setup_tray(app.handle())?;
            Ok(())
        })
        .build(tauri::generate_context!())?;

    app.run(|_app_handle, event| {
        if let RunEvent::ExitRequested { api, .. } = event {
            if !EXITING.load(Ordering::Acquire) {
                api.prevent_exit();
            }
        }
    });

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("RAM Release failed to start: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tray_menu_id_handles_known_and_unknown_ids() {
        assert_eq!(
            parse_tray_menu_id(MENU_OPEN_ID),
            Some(TrayAction::OpenWindow)
        );
        assert_eq!(parse_tray_menu_id(MENU_QUIT_ID), Some(TrayAction::QuitApp));
        assert_eq!(parse_tray_menu_id("unknown"), None);
    }
}
