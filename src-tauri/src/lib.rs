pub mod catalog;
pub mod commands;
pub mod config;
pub mod cover;
pub mod discord;
pub mod image_proxy;
pub mod layout;
pub mod logger;
pub mod models;
pub mod music;
pub mod overrides;
pub mod presence;
pub mod similarity;
pub mod startup;
pub mod timeline;
pub mod tray;
pub mod updater;
pub mod vlc;

use crate::catalog::CatalogResolver;
use crate::config::ConfigService;
use crate::cover::{CoverResolver, CoverStore, CoverUploader};
use crate::discord::DiscordClient;
use crate::image_proxy::ImageProxy;
use crate::music::{ArtworkResolver, MusicResolver};
use crate::overrides::OverrideStore;
use crate::presence::{MediaInfoService, PresenceLoop, PresenceService};
use crate::startup::{set_start_at_login, was_launched_at_login};
use crate::updater::UpdaterService;
use crate::vlc::{sync_vlc_config, VlcClient};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::window::Color;
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};

pub struct AppState {
    pub http: reqwest::Client,
    pub config: Arc<ConfigService>,
    pub vlc: Arc<VlcClient>,
    pub discord: Arc<DiscordClient>,
    pub overrides: Arc<OverrideStore>,
    pub cover_store: Arc<CoverStore>,
    pub cover_resolver: Arc<CoverResolver>,
    pub catalog: Arc<CatalogResolver>,
    pub music: Arc<MusicResolver>,
    pub artwork: Arc<ArtworkResolver>,
    pub image_proxy: Arc<ImageProxy>,
    pub presence_service: Arc<PresenceService>,
    pub presence_loop: Arc<PresenceLoop>,
    pub media_info: Arc<MediaInfoService>,
    pub updater: Arc<UpdaterService>,
    pub is_quitting: AtomicBool,
}

pub fn show_or_create_main_window(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.presence_loop.wake_loop();
    state.updater.check_on_window_open();

    if !state.discord.is_connected() && state.discord.is_rpc_enabled() {
        let discord = state.discord.clone();
        tauri::async_runtime::spawn(async move {
            let _ = discord.connect().await;
        });
    }

    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return;
    }

    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("VLC Oxide")
        .inner_size(900.0, 680.0)
        .min_inner_size(750.0, 600.0)
        .resizable(true)
        .decorations(false)
        .center()
        .background_color(Color(0, 0, 0, 255));

    match builder.build() {
        Ok(win) => {
            let win_clone = win.clone();
            let app_clone = app.clone();
            win.on_window_event(move |event| match event {
                WindowEvent::Resized(_) => {
                    if let Ok(maximized) = win_clone.is_maximized() {
                        let _ = win_clone.emit("window:maximized-change", maximized);
                    }
                }
                WindowEvent::CloseRequested { api, .. } => {
                    let st = app_clone.state::<AppState>();
                    if st.config.get_all().minimize_to_tray && !st.is_quitting.load(Ordering::SeqCst)
                    {
                        // Let the window destroy cleanly so WebView2 exits completely;
                        // ExitRequested will keep the Rust tray backend running.
                        let _ = api;
                    } else {
                        st.is_quitting.store(true, Ordering::SeqCst);
                    }
                }
                WindowEvent::Destroyed => {
                    let st = app_clone.state::<AppState>();
                    let proxy = st.image_proxy.clone();
                    tauri::async_runtime::spawn(async move {
                        proxy.clear().await;
                    });
                    logger::info("Main window destroyed — WebView2 released (tray-only mode)");
                }
                _ => {}
            });
            let _ = win.set_focus();
        }
        Err(e) => {
            logger::error(format!("Failed to create main window: {e}"));
        }
    }
}

pub fn run() {
    logger::init();
    logger::info(format!(
        "Starting VLC Oxide (Rust + Tauri v2) v{}",
        env!("CARGO_PKG_VERSION")
    ));

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_or_create_main_window(app);
        }))
        .setup(|app| {
            let _enter = tauri::async_runtime::handle().inner().enter();

            let http = reqwest::Client::builder()
                .pool_max_idle_per_host(4)
                .pool_idle_timeout(Duration::from_secs(30))
                .build()
                .expect("failed to build HTTP client");

            let config = ConfigService::new();
            let vlc = VlcClient::new(config.clone());
            sync_vlc_config(&config, &vlc);
            set_start_at_login(config.get_all().start_with_system);
            let discord = DiscordClient::new(config.clone());
            let overrides = OverrideStore::new();
            let cover_store = CoverStore::new(config.clone());
            cover_store.cleanup_expired();
            let cover_uploader = CoverUploader::new(http.clone());
            let cover_resolver = CoverResolver::new(vlc.clone(), cover_store.clone(), cover_uploader);
            let catalog = CatalogResolver::new(http.clone(), overrides.clone());
            let resource_dir = app.path().resource_dir().ok();
            let music = MusicResolver::new(
                http.clone(),
                overrides.clone(),
                vlc.clone(),
                resource_dir.as_deref(),
            );
            let artwork = ArtworkResolver::new(cover_resolver.clone(), music.clone());
            let image_proxy = ImageProxy::new(http.clone());
            let presence_service = PresenceService::new(
                config.clone(),
                artwork.clone(),
                catalog.clone(),
                music.clone(),
            );
            let presence_loop = PresenceLoop::new(
                config.clone(),
                discord.clone(),
                vlc.clone(),
                presence_service.clone(),
            );
            let media_info = MediaInfoService::new(
                vlc.clone(),
                artwork.clone(),
                catalog.clone(),
                music.clone(),
                image_proxy.clone(),
            );
            let updater = UpdaterService::new(http.clone(), app.handle().clone());

            let should_start_minimized = {
                let cfg = config.get_all();
                was_launched_at_login() && !cfg.is_first_run && cfg.minimize_to_tray && cfg.start_with_system
            };

            app.manage(AppState {
                http,
                config,
                vlc,
                discord,
                overrides,
                cover_store,
                cover_resolver,
                catalog,
                music,
                artwork,
                image_proxy,
                presence_service,
                presence_loop: presence_loop.clone(),
                media_info,
                updater: updater.clone(),
                is_quitting: AtomicBool::new(false),
            });

            tray::setup_tray(app.handle())?;

            presence_loop.start();
            updater.start();

            if should_start_minimized {
                logger::info("Started minimized to tray (--autostart); skipping WebView2 creation");
            } else {
                show_or_create_main_window(app.handle());
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::config_get,
            commands::config_set,
            commands::metadata_clear_cache,
            commands::vlc_config_get,
            commands::vlc_config_set,
            commands::vlc_status_get,
            commands::vlc_status_check,
            commands::discord_connect,
            commands::discord_disconnect,
            commands::discord_status,
            commands::discord_update,
            commands::discord_start_loop,
            commands::discord_stop_loop,
            commands::discord_reconnect,
            commands::discord_presence_last,
            commands::media_get_info,
            commands::image_proxy,
            commands::overrides_list,
            commands::overrides_save,
            commands::overrides_delete,
            commands::window_minimize,
            commands::window_maximize,
            commands::window_close,
            commands::window_is_maximized,
            commands::system_platform,
            commands::app_is_portable,
            commands::update_check,
            commands::update_download,
            commands::update_status,
            commands::update_current,
            commands::update_installation_type,
            commands::update_open_release_page,
            commands::log_message,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|app_handle, event| {
        if let RunEvent::ExitRequested { api, .. } = event {
            let state = app_handle.state::<AppState>();
            if !state.is_quitting.load(Ordering::SeqCst) && state.config.get_all().minimize_to_tray {
                api.prevent_exit();
            }
        }
    });
}
