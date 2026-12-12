use crate::logger;
use crate::startup::{is_portable, set_start_at_login};
use crate::{show_or_create_main_window, AppState};
use chrono::{Local, TimeZone};
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::image::Image;
use tauri::menu::{CheckMenuItemBuilder, Menu, MenuBuilder, MenuItemBuilder, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

pub const TRAY_ID: &str = "main-tray";

fn format_until_time(ts_ms: i64) -> String {
    match Local.timestamp_millis_opt(ts_ms).single() {
        Some(dt) => dt.format("%H:%M").to_string(),
        None => "later".into(),
    }
}

fn build_tray_menu(app: &AppHandle, state: &AppState) -> tauri::Result<Menu<Wry>> {
    let cfg = state.config.get_all();
    let rpc_enabled = state.discord.is_rpc_enabled();

    let rpc_label = if rpc_enabled {
        "Rich Presence".to_string()
    } else if let Some(until) = cfg.rpc_disabled_until {
        format!("Rich Presence (off until {})", format_until_time(until))
    } else {
        "Rich Presence (off)".to_string()
    };

    let open_item = MenuItemBuilder::with_id("open", "Open VLC Oxide").build(app)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let minimize_item = CheckMenuItemBuilder::with_id("minimize-to-tray", "Minimize to Tray")
        .checked(cfg.minimize_to_tray)
        .build(app)?;

    let mut builder = MenuBuilder::new(app)
        .item(&open_item)
        .item(&sep1)
        .item(&minimize_item);

    if !is_portable() {
        let start_item = CheckMenuItemBuilder::with_id("start-with-system", "Start with System")
            .checked(cfg.start_with_system)
            .build(app)?;
        builder = builder.item(&start_item);
    }

    let sep2 = PredefinedMenuItem::separator(app)?;
    let rpc_item = CheckMenuItemBuilder::with_id("rpc-toggle", rpc_label)
        .checked(rpc_enabled)
        .build(app)?;
    let d15 = MenuItemBuilder::with_id("rpc-disable-15", "Disable for 15 minutes")
        .enabled(rpc_enabled)
        .build(app)?;
    let d60 = MenuItemBuilder::with_id("rpc-disable-60", "Disable for 1 hour")
        .enabled(rpc_enabled)
        .build(app)?;
    let d120 = MenuItemBuilder::with_id("rpc-disable-120", "Disable for 2 hours")
        .enabled(rpc_enabled)
        .build(app)?;
    let sep3 = PredefinedMenuItem::separator(app)?;
    let exit_item = MenuItemBuilder::with_id("exit", "Exit").build(app)?;

    builder
        .item(&sep2)
        .item(&rpc_item)
        .item(&d15)
        .item(&d60)
        .item(&d120)
        .item(&sep3)
        .item(&exit_item)
        .build()
}

pub fn refresh_tray_menu(app: &AppHandle) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let state = app.state::<AppState>();
        match build_tray_menu(app, &state) {
            Ok(menu) => {
                let _ = tray.set_menu(Some(menu));
            }
            Err(e) => logger::error(format!("Failed to rebuild tray menu: {e}")),
        }
    }
}

pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let state = app.state::<AppState>();
    let menu = build_tray_menu(app, &state)?;
    let icon = Image::from_bytes(include_bytes!("../icons/32x32.png"))?;

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("VLC Oxide")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_or_create_main_window(tray.app_handle());
            }
        })
        .on_menu_event(|app, event| {
            let state = app.state::<AppState>();
            match event.id().as_ref() {
                "open" => {
                    show_or_create_main_window(app);
                }
                "minimize-to-tray" => {
                    let next = !state.config.get_all().minimize_to_tray;
                    state.config.set_key("minimizeToTray", serde_json::Value::Bool(next));
                }
                "start-with-system" => {
                    let next = !state.config.get_all().start_with_system;
                    state.config.set_key("startWithSystem", serde_json::Value::Bool(next));
                    set_start_at_login(next);
                }
                "rpc-toggle" => {
                    if state.discord.is_rpc_enabled() {
                        state.discord.disable_rpc();
                    } else {
                        state.discord.enable_rpc();
                    }
                    state.presence_loop.force_next_update();
                    state.presence_loop.wake_loop();
                }
                "rpc-disable-15" => {
                    state.discord.disable_rpc_temporary(15);
                    state.presence_loop.force_next_update();
                    state.presence_loop.wake_loop();
                }
                "rpc-disable-60" => {
                    state.discord.disable_rpc_temporary(60);
                    state.presence_loop.force_next_update();
                    state.presence_loop.wake_loop();
                }
                "rpc-disable-120" => {
                    state.discord.disable_rpc_temporary(120);
                    state.presence_loop.force_next_update();
                    state.presence_loop.wake_loop();
                }
                "exit" => {
                    state.is_quitting.store(true, Ordering::SeqCst);
                    state.presence_loop.stop();
                    let discord = state.discord.clone();
                    let app_clone = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = tokio::time::timeout(Duration::from_secs(2), discord.close()).await;
                        app_clone.exit(0);
                    });
                }
                _ => {}
            }
        })
        .build(app)?;

    // Reactive tray menu updates + one-shot timer when temporary RPC disable expires
    let app_handle = app.clone();
    let mut rx = state.config.subscribe();
    tauri::async_runtime::spawn(async move {
        let mut expiry_deadline: Option<i64> = app_handle
            .state::<AppState>()
            .config
            .get_all()
            .rpc_disabled_until;

        loop {
            let sleep_fut = async {
                if let Some(until_ms) = expiry_deadline {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    let wait_ms = (until_ms - now).max(250) as u64;
                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            tokio::select! {
                res = rx.recv() => {
                    match res {
                        Ok(key) => {
                            if matches!(
                                key.as_str(),
                                "minimizeToTray" | "startWithSystem" | "rpcEnabled" | "rpcDisabledUntil"
                            ) {
                                expiry_deadline = app_handle
                                    .state::<AppState>()
                                    .config
                                    .get_all()
                                    .rpc_disabled_until;
                                refresh_tray_menu(&app_handle);
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            expiry_deadline = app_handle
                                .state::<AppState>()
                                .config
                                .get_all()
                                .rpc_disabled_until;
                            refresh_tray_menu(&app_handle);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = sleep_fut => {
                    // Re-evaluate expiry through Discord client so config clears and tray updates
                    let st = app_handle.state::<AppState>();
                    let _ = st.discord.is_rpc_enabled();
                    expiry_deadline = st.config.get_all().rpc_disabled_until;
                    refresh_tray_menu(&app_handle);
                }
            }
        }
    });

    logger::info("System tray initialized");
    Ok(())
}
