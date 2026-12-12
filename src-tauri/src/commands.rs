use crate::logger;
use crate::models::{
    ClearCacheResponse, LastSentPresence, MediaInfoResponse, OverrideDraft, OverrideListEntry,
    OverrideSaveResult, UpdateAvailability, UpdateCheckResult, UpdateStatusResponse, VlcConfig,
    VlcConnectionStatus, VlcStatus,
};
use crate::overrides::{cover_of_draft, verify_cover_url};
use crate::startup::{is_portable, set_start_at_login};
use crate::vlc::{get_vlc_config, setup_vlc_config};
use crate::AppState;
use serde_json::Value;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, State, WebviewWindow};

// ─── Config & Metadata ─────────────────────────────────────────────────────

#[tauri::command]
pub fn config_get(key: Option<String>, state: State<'_, AppState>) -> Value {
    state.config.get_value(key.as_deref())
}

#[tauri::command]
pub fn config_set(key: String, value: Value, state: State<'_, AppState>) -> bool {
    let ok = state.config.set_key(&key, value.clone());
    if ok && key == "startWithSystem" {
        if let Some(enabled) = value.as_bool() {
            set_start_at_login(enabled);
        }
    }
    ok
}

#[tauri::command]
pub async fn metadata_clear_cache(state: State<'_, AppState>) -> Result<ClearCacheResponse, String> {
    let removed = state.cover_store.clear_all();
    state.cover_resolver.clear_memory_cache();
    state.image_proxy.clear().await;
    Ok(ClearCacheResponse {
        success: true,
        message: format!("Cleared {removed} cached cover metadata entries"),
        files_removed: removed,
    })
}

// ─── VLC ───────────────────────────────────────────────────────────────────

#[tauri::command]
pub fn vlc_config_get(state: State<'_, AppState>) -> VlcConfig {
    get_vlc_config(&state.config, &state.vlc)
}

#[tauri::command]
pub fn vlc_config_set(config: VlcConfig, state: State<'_, AppState>) -> bool {
    setup_vlc_config(&state.config, &state.vlc, config)
}

#[tauri::command]
pub async fn vlc_status_get(
    force_update: Option<bool>,
    state: State<'_, AppState>,
) -> Result<Option<VlcStatus>, String> {
    Ok(state
        .vlc
        .read_status(force_update.unwrap_or(false))
        .await)
}

#[tauri::command]
pub async fn vlc_status_check(state: State<'_, AppState>) -> Result<VlcConnectionStatus, String> {
    Ok(state.vlc.check_vlc_status().await)
}

// ─── Discord ───────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn discord_connect(state: State<'_, AppState>) -> Result<bool, String> {
    Ok(state.discord.connect().await)
}

#[tauri::command]
pub async fn discord_disconnect(state: State<'_, AppState>) -> Result<bool, String> {
    state.discord.close().await;
    Ok(true)
}

#[tauri::command]
pub fn discord_status(state: State<'_, AppState>) -> bool {
    state.discord.is_connected()
}

#[tauri::command]
pub async fn discord_update(state: State<'_, AppState>) -> Result<bool, String> {
    Ok(state.presence_loop.update_presence(true).await)
}

#[tauri::command]
pub fn discord_start_loop(state: State<'_, AppState>) -> bool {
    state.presence_loop.start()
}

#[tauri::command]
pub fn discord_stop_loop(state: State<'_, AppState>) -> bool {
    state.presence_loop.stop();
    true
}

#[tauri::command]
pub async fn discord_reconnect(state: State<'_, AppState>) -> Result<bool, String> {
    logger::info("Forcing Discord reconnection");
    Ok(state.discord.force_reconnect().await)
}

#[tauri::command]
pub fn discord_presence_last(state: State<'_, AppState>) -> LastSentPresence {
    state.presence_loop.get_last_presence()
}

// ─── Media & Image Proxy ───────────────────────────────────────────────────

#[tauri::command]
pub async fn media_get_info(
    state: State<'_, AppState>,
) -> Result<Option<MediaInfoResponse>, String> {
    Ok(state.media_info.get_current_media_info().await)
}

#[tauri::command]
pub async fn image_proxy(url: String, state: State<'_, AppState>) -> Result<Option<String>, String> {
    Ok(state.image_proxy.get_image_as_data_url(&url).await)
}

// ─── Overrides ─────────────────────────────────────────────────────────────

#[tauri::command]
pub fn overrides_list(state: State<'_, AppState>) -> Vec<OverrideListEntry> {
    state.overrides.list()
}

#[tauri::command]
pub async fn overrides_save(
    key: String,
    draft: OverrideDraft,
    state: State<'_, AppState>,
) -> Result<OverrideSaveResult, String> {
    if let Some(cover_url) = cover_of_draft(&draft) {
        if let Some(failure) = verify_cover_url(&state.http, cover_url).await {
            return Ok(failure);
        }
    }

    if let Err(e) = state.overrides.save(&key, draft) {
        logger::warn(format!("Override save refused: {e}"));
        return Ok(OverrideSaveResult::StoreRefused {
            saved: false,
            reason: "store-refused",
        });
    }

    state.catalog.evict_override(&key);
    state.music.evict_override(&key);
    state.presence_loop.force_next_update();
    state.presence_loop.wake_loop();
    logger::info("Saved an override");
    Ok(OverrideSaveResult::Saved { saved: true })
}

#[tauri::command]
pub fn overrides_delete(key: String, state: State<'_, AppState>) -> bool {
    state.overrides.delete(&key);
    state.catalog.evict_override(&key);
    state.music.evict_override(&key);
    state.presence_loop.force_next_update();
    state.presence_loop.wake_loop();
    logger::info("Deleted an override");
    true
}

// ─── Window & System ───────────────────────────────────────────────────────

#[tauri::command]
pub fn window_minimize(window: WebviewWindow, state: State<'_, AppState>) {
    if state.config.get_all().minimize_to_tray {
        let _ = window.destroy();
    } else {
        let _ = window.minimize();
    }
}

#[tauri::command]
pub fn window_maximize(window: WebviewWindow) {
    if window.is_maximized().unwrap_or(false) {
        let _ = window.unmaximize();
    } else {
        let _ = window.maximize();
    }
}

#[tauri::command]
pub fn window_close(app: AppHandle, window: WebviewWindow, state: State<'_, AppState>) {
    if state.config.get_all().minimize_to_tray {
        let _ = window.destroy();
    } else {
        state.is_quitting.store(true, Ordering::SeqCst);
        state.presence_loop.stop();
        let _ = window.destroy();
        app.exit(0);
    }
}

#[tauri::command]
pub fn window_is_maximized(window: WebviewWindow) -> bool {
    window.is_maximized().unwrap_or(false)
}

#[tauri::command]
pub fn system_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

#[tauri::command]
pub fn app_is_portable() -> bool {
    is_portable()
}

// ─── Updates ───────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn update_check(state: State<'_, AppState>) -> Result<UpdateCheckResult, String> {
    Ok(state.updater.check_now().await)
}

#[tauri::command]
pub fn update_download(state: State<'_, AppState>) -> bool {
    state.updater.open_release_page();
    true
}

#[tauri::command]
pub fn update_status(state: State<'_, AppState>) -> UpdateStatusResponse {
    state.updater.get_status()
}

#[tauri::command]
pub fn update_current(state: State<'_, AppState>) -> UpdateAvailability {
    state.updater.get_current()
}

#[tauri::command]
pub fn update_installation_type(state: State<'_, AppState>) -> &'static str {
    state.updater.get_installation_type()
}

#[tauri::command]
pub fn update_open_release_page(state: State<'_, AppState>) {
    state.updater.open_release_page();
}

// ─── Logging ───────────────────────────────────────────────────────────────

#[tauri::command]
pub fn log_message(level: String, message: String) {
    match level.as_str() {
        "error" => logger::error(format!("[renderer] {message}")),
        "warn" => logger::warn(format!("[renderer] {message}")),
        _ => logger::info(format!("[renderer] {message}")),
    }
}
