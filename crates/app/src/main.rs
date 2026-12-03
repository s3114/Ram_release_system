#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;

use std::sync::atomic::{AtomicBool, Ordering};

use bridge::{
    is_helper_registered, load_bootstrap, load_combined_logs, register_helper_with_uac,
    run_privileged_controller, run_readonly_evaluation, save_config_via_helper, BootstrapData,
};
use ramrelease_core::{
    AppPaths, Config, ControllerResult, HelperCommand, LogEntry, MemoryReader, MemorySnapshot,
    OperationMode, Win32MemoryReader,
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder,
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_notification::NotificationExt;

const MAIN_WINDOW_LABEL: &str = "main";
const MENU_OPEN_ID: &str = "open";
const MENU_APPLY_ID: &str = "apply";
const MENU_RESTORE_ID: &str = "restore";
const MENU_QUIT_ID: &str = "quit";
const EVENT_CONTROLLER_RESULT: &str = "controller-result";

static EXITING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayAction {
    OpenWindow,
    Apply,
    Restore,
    QuitApp,
}

fn parse_tray_menu_id(id: &str) -> Option<TrayAction> {
    match id {
        MENU_OPEN_ID => Some(TrayAction::OpenWindow),
        MENU_APPLY_ID => Some(TrayAction::Apply),
        MENU_RESTORE_ID => Some(TrayAction::Restore),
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
        .inner_size(1040.0, 740.0)
        .min_inner_size(760.0, 560.0)
        .resizable(true)
        .build()?;

    Ok(())
}

fn send_notification(app: &AppHandle, title: &str, body: &str) {
    if let Err(err) = app.notification().builder().title(title).body(body).show() {
        eprintln!("failed to send notification: {err}");
    }
}

fn format_controller_notification(action: &str, res: &ControllerResult) -> (String, String) {
    if !res.ok {
        return (
            format!("RAM Release - {action} 失敗"),
            if res.error.is_empty() {
                "操作に失敗しました。ログを確認してください。".to_string()
            } else {
                res.error.clone()
            },
        );
    }

    let mut details = Vec::new();
    if let Some(mem) = &res.memory {
        if mem.before.is_some() {
            details.push(format!(
                "解放: {:.1} MB (空き {:.1} MB)",
                mem.freed_mb, mem.after.free_mb
            ));
        } else {
            details.push(format!("空きメモリ: {:.1} MB", mem.after.free_mb));
        }
    }
    if !res.warnings.is_empty() {
        details.push(format!("警告: {} 件", res.warnings.len()));
    }
    let body = if details.is_empty() {
        res.summary.clone()
    } else {
        details.join(" / ")
    };

    (format!("RAM Release - {action} 完了"), body)
}

fn spawn_tray_controller_action(app: AppHandle, command: HelperCommand, label: &'static str) {
    std::thread::spawn(move || match run_privileged_controller(command) {
        Ok(res) => {
            let (title, body) = format_controller_notification(label, &res);
            send_notification(&app, &title, &body);
            let _ = app.emit(EVENT_CONTROLLER_RESULT, &res);
        }
        Err(err) => {
            send_notification(
                &app,
                &format!("RAM Release - {label} エラー"),
                &err.user_message(),
            );
        }
    });
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let open_item = MenuItem::with_id(app, MENU_OPEN_ID, "開く", true, None::<&str>)?;
    let apply_item = MenuItem::with_id(app, MENU_APPLY_ID, "Apply", true, None::<&str>)?;
    let restore_item = MenuItem::with_id(app, MENU_RESTORE_ID, "Restore", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, MENU_QUIT_ID, "終了", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open_item, &apply_item, &restore_item, &quit_item])?;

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
                    TrayAction::Apply => {
                        spawn_tray_controller_action(app.clone(), HelperCommand::Apply, "Apply");
                    }
                    TrayAction::Restore => {
                        spawn_tray_controller_action(
                            app.clone(),
                            HelperCommand::Restore,
                            "Restore",
                        );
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

#[tauri::command]
fn get_bootstrap(app: AppHandle) -> Result<BootstrapData, String> {
    let autostart_enabled = app.autolaunch().is_enabled().unwrap_or(false);
    load_bootstrap(autostart_enabled).map_err(|e| e.user_message())
}

#[tauri::command]
fn get_memory_snapshot() -> Result<MemorySnapshot, String> {
    Win32MemoryReader.snapshot().map_err(|e| e.user_message())
}

#[tauri::command]
fn get_logs() -> Result<Vec<LogEntry>, String> {
    let paths = AppPaths::from_program_data();
    load_combined_logs(&paths).map_err(|e| e.user_message())
}

#[tauri::command]
async fn save_config(app: AppHandle, config: Config) -> Result<Config, String> {
    let autostart_requested = config.autostart;
    if autostart_requested {
        app.autolaunch().enable().map_err(|e| e.to_string())?;
    } else {
        app.autolaunch().disable().map_err(|e| e.to_string())?;
    }

    let mut saved = tauri::async_runtime::spawn_blocking(move || save_config_via_helper(&config))
        .await
        .map_err(|e| format!("設定保存タスクの実行に失敗しました: {e}"))?
        .map_err(|e| e.user_message())?;

    saved.autostart = app.autolaunch().is_enabled().unwrap_or(autostart_requested);
    Ok(saved)
}

#[tauri::command]
async fn register_helper_task() -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(register_helper_with_uac)
        .await
        .map_err(|e| format!("ヘルパー登録タスクの実行に失敗しました: {e}"))?
        .map_err(|e| e.user_message())?;
    Ok(is_helper_registered())
}

#[tauri::command]
async fn run_status() -> Result<ControllerResult, String> {
    tauri::async_runtime::spawn_blocking(|| run_readonly_evaluation(OperationMode::Status))
        .await
        .map_err(|e| format!("Status タスクの実行に失敗しました: {e}"))?
        .map_err(|e| e.user_message())
}

#[tauri::command]
async fn run_dry_run() -> Result<ControllerResult, String> {
    tauri::async_runtime::spawn_blocking(|| run_readonly_evaluation(OperationMode::DryRun))
        .await
        .map_err(|e| format!("DryRun タスクの実行に失敗しました: {e}"))?
        .map_err(|e| e.user_message())
}

#[tauri::command]
async fn apply(app: AppHandle) -> Result<ControllerResult, String> {
    let res =
        tauri::async_runtime::spawn_blocking(|| run_privileged_controller(HelperCommand::Apply))
            .await
            .map_err(|e| format!("Apply タスクの実行に失敗しました: {e}"))?
            .map_err(|e| e.user_message())?;

    let (title, body) = format_controller_notification("Apply", &res);
    send_notification(&app, &title, &body);
    Ok(res)
}

#[tauri::command]
async fn restore(app: AppHandle) -> Result<ControllerResult, String> {
    let res =
        tauri::async_runtime::spawn_blocking(|| run_privileged_controller(HelperCommand::Restore))
            .await
            .map_err(|e| format!("Restore タスクの実行に失敗しました: {e}"))?
            .map_err(|e| e.user_message())?;

    let (title, body) = format_controller_notification("Restore", &res);
    send_notification(&app, &title, &body);
    Ok(res)
}

fn run() -> tauri::Result<()> {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Err(err) = show_or_create_main_window(app) {
                eprintln!("failed to focus main window on second instance: {err}");
            }
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .invoke_handler(tauri::generate_handler![
            get_bootstrap,
            get_memory_snapshot,
            get_logs,
            save_config,
            register_helper_task,
            run_status,
            run_dry_run,
            apply,
            restore,
        ])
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
        assert_eq!(parse_tray_menu_id(MENU_APPLY_ID), Some(TrayAction::Apply));
        assert_eq!(
            parse_tray_menu_id(MENU_RESTORE_ID),
            Some(TrayAction::Restore)
        );
        assert_eq!(parse_tray_menu_id(MENU_QUIT_ID), Some(TrayAction::QuitApp));
        assert_eq!(parse_tray_menu_id("unknown"), None);
    }

    #[test]
    fn tauri_conf_and_nsis_hooks_satisfy_installer_requirements() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json"))
            .expect("tauri.conf.json should be valid JSON");
        assert_eq!(conf["app"]["withGlobalTauri"], true);
        assert_eq!(
            conf["build"]["beforeBuildCommand"],
            "cargo build --release --package ramrelease-helper"
        );
        assert_eq!(
            conf["bundle"]["windows"]["webviewInstallMode"]["type"],
            "downloadBootstrapper"
        );
        assert_eq!(
            conf["bundle"]["windows"]["nsis"]["installMode"],
            "perMachine"
        );
        assert_eq!(
            conf["bundle"]["windows"]["nsis"]["installerHooks"],
            "../../installer/hooks.nsh"
        );

        let hooks = include_str!("../../../installer/hooks.nsh");
        assert!(hooks.contains("!macro NSIS_HOOK_PREINSTALL"));
        assert!(hooks.contains("!macro NSIS_HOOK_POSTINSTALL"));
        assert!(hooks.contains("!macro NSIS_HOOK_PREUNINSTALL"));
        assert!(hooks.contains("!macro NSIS_HOOK_POSTUNINSTALL"));
        assert!(hooks.contains("ramrelease-helper.exe"));
        assert!(hooks.contains("register-task"));
        assert!(hooks.contains("unregister-task"));
        assert!(hooks.contains("state-*.json"));
        assert!(hooks.contains("restore"));
    }
}
