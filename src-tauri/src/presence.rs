use crate::catalog::{parse_video, CatalogResolver, CatalogResult, ParsedVideo};
use crate::config::ConfigService;
use crate::discord::DiscordClient;
use crate::image_proxy::ImageProxy;
use crate::layout::{
    render_line, resolve_music_layout, resolve_video_layout, video_variables, VideoFacts,
};
use crate::logger;
use crate::models::{
    ContentMetadata, CorrectedTags, DetectedMediaInfo, DiscordPresenceData, LastSentPresence,
    MediaInfoResponse, VlcStatus,
};
use crate::music::{ArtworkResolver, MusicResolver};
use crate::timeline::{Timeline, TimelineWindow};
use crate::vlc::VlcClient;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use url::Url;

const MAX_IDLE_BACKOFF_MS: u64 = 10_000;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn first_non_empty<'a>(candidates: &[Option<&'a str>]) -> &'a str {
    for c in candidates {
        if let Some(s) = c {
            if !s.is_empty() {
                return s;
            }
        }
    }
    ""
}

fn reachable_by_discord(candidate: Option<&str>) -> bool {
    let Some(c) = candidate else {
        return false;
    };
    match Url::parse(c) {
        Ok(u) => matches!(u.scheme(), "http" | "https"),
        Err(_) => false,
    }
}

fn large_image_for(fallback: &str, candidates: &[Option<&str>]) -> String {
    for c in candidates {
        if reachable_by_discord(*c) {
            return c.unwrap().to_string();
        }
    }
    fallback.to_string()
}

pub fn format_discord_text(text: &str, max_len: usize) -> String {
    if text.is_empty() {
        return String::new();
    }
    let char_count = text.chars().count();
    if char_count > max_len {
        let prefix: String = text.chars().take(max_len.saturating_sub(3)).collect();
        return format!("{prefix}...");
    }
    if char_count == 1 {
        return format!("{text}\u{200b}");
    }
    text.to_string()
}

pub fn presence_key(status: &VlcStatus, epoch: u64) -> String {
    format!(
        "{}|{}|{}|{}|{}|{}|{}",
        status
            .plid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "none".into()),
        status.status,
        status.media.title.as_deref().unwrap_or(""),
        status.media.artist.as_deref().unwrap_or(""),
        status.media.album.as_deref().unwrap_or(""),
        status.playback.rate,
        epoch
    )
}

// ─── PresenceService ───────────────────────────────────────────────────────

pub struct PresenceService {
    config: Arc<ConfigService>,
    artwork: Arc<ArtworkResolver>,
    catalog: Arc<CatalogResolver>,
    music: Arc<MusicResolver>,
}

impl PresenceService {
    pub fn new(
        config: Arc<ConfigService>,
        artwork: Arc<ArtworkResolver>,
        catalog: Arc<CatalogResolver>,
        music: Arc<MusicResolver>,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            artwork,
            catalog,
            music,
        })
    }

    pub async fn build_presence(
        &self,
        status: Option<&VlcStatus>,
        window: TimelineWindow,
    ) -> Option<DiscordPresenceData> {
        let status = status?;
        if !status.active {
            return None;
        }
        let is_playing = match status.status.as_str() {
            "playing" => true,
            "paused" => false,
            _ => return None,
        };

        let cfg = self.config.get_all();
        let media = &status.media;
        let is_video = status.media_type == "video";
        let activity_type: u8 = if is_video { 3 } else { 2 }; // Watching = 3, Listening = 2

        let catalog_res: Option<CatalogResult> = if is_video {
            self.catalog.resolve(status).await
        } else {
            None
        };
        let local_parse: Option<ParsedVideo> = if is_video {
            Some(parse_video(media.title.as_deref().unwrap_or("")))
        } else {
            None
        };

        let cover = if !is_video {
            self.artwork.resolve(status).await
        } else {
            None
        };
        let corrected: Option<CorrectedTags> = if !is_video {
            self.music.corrected_tags_for(status).await
        } else {
            None
        };

        let music_layout = resolve_music_layout(cfg.layout_preset.as_ref());
        let video_layout = resolve_video_layout(cfg.video_layout_preset.as_ref());

        let (details_raw, state_raw, activity_name_raw, large_text_raw) = if is_video {
            let is_tv = match &catalog_res {
                Some(c) => c.media_kind == "tv",
                None => local_parse
                    .as_ref()
                    .map(|p| p.season.is_some() || p.episode.is_some())
                    .unwrap_or(false),
            };
            let facts = VideoFacts {
                title: first_non_empty(&[
                    catalog_res.as_ref().map(|c| c.title.as_str()),
                    local_parse.as_ref().map(|p| p.title.as_str()),
                    media.title.as_deref(),
                ])
                .to_string(),
                season: if is_tv {
                    catalog_res
                        .as_ref()
                        .and_then(|c| c.season)
                        .or_else(|| local_parse.as_ref().and_then(|p| p.season))
                } else {
                    None
                },
                episode: if is_tv {
                    catalog_res
                        .as_ref()
                        .and_then(|c| c.episode)
                        .or_else(|| local_parse.as_ref().and_then(|p| p.episode))
                } else {
                    None
                },
                year: local_parse.as_ref().and_then(|p| p.year),
            };
            let vars = video_variables(&facts);
            (
                render_line(&video_layout.details, &vars),
                render_line(&video_layout.state, &vars),
                String::new(),
                String::new(),
            )
        } else {
            let mut vars = HashMap::new();
            vars.insert(
                "title".into(),
                first_non_empty(&[
                    corrected.as_ref().and_then(|c| c.title.as_deref()),
                    media.title.as_deref(),
                ])
                .to_string(),
            );
            vars.insert(
                "artist".into(),
                first_non_empty(&[
                    corrected.as_ref().and_then(|c| c.artist.as_deref()),
                    media.artist.as_deref(),
                ])
                .to_string(),
            );
            vars.insert(
                "album".into(),
                media.album.clone().unwrap_or_default(),
            );
            (
                render_line(&music_layout.details, &vars),
                render_line(&music_layout.state, &vars),
                render_line(&music_layout.activity_name, &vars),
                render_line(&music_layout.large_text, &vars),
            )
        };

        let details = format_discord_text(&details_raw, 128);
        let state = format_discord_text(&state_raw, 128);

        let mut small_text = if is_playing {
            "Playing".to_string()
        } else {
            "Paused".to_string()
        };
        if is_video {
            if let Some(vi) = status.video_info {
                if vi.width > 0 && vi.height > 0 {
                    small_text.push_str(&format!(", {}x{}", vi.width, vi.height));
                }
            }
        }

        let large_image = large_image_for(
            &cfg.large_image,
            &[
                cover.as_deref(),
                catalog_res.as_ref().and_then(|c| c.poster.as_deref()),
                media.artwork_url.as_deref(),
            ],
        );

        let large_text = format_discord_text(&large_text_raw, 128);

        Some(DiscordPresenceData {
            details: if details.is_empty() {
                None
            } else {
                Some(details)
            },
            state: if state.is_empty() { None } else { Some(state) },
            start_timestamp: if is_playing { window.start } else { None },
            end_timestamp: if is_playing { window.end } else { None },
            large_image: Some(large_image),
            large_text: if large_text.is_empty() {
                None
            } else {
                Some(large_text)
            },
            small_image: Some(if is_playing {
                cfg.playing_image
            } else {
                cfg.paused_image
            }),
            small_text: Some(small_text),
            party_id: None,
            party_size: None,
            buttons: None,
            instance: None,
            activity_type: Some(activity_type),
            name: if activity_name_raw.is_empty() {
                None
            } else {
                Some(activity_name_raw)
            },
        })
    }
}

// ─── MediaInfoService ──────────────────────────────────────────────────────

pub struct MediaInfoService {
    vlc: Arc<VlcClient>,
    artwork: Arc<ArtworkResolver>,
    catalog: Arc<CatalogResolver>,
    music: Arc<MusicResolver>,
    image_proxy: Arc<ImageProxy>,
}

impl MediaInfoService {
    pub fn new(
        vlc: Arc<VlcClient>,
        artwork: Arc<ArtworkResolver>,
        catalog: Arc<CatalogResolver>,
        music: Arc<MusicResolver>,
        image_proxy: Arc<ImageProxy>,
    ) -> Arc<Self> {
        Arc::new(Self {
            vlc,
            artwork,
            catalog,
            music,
            image_proxy,
        })
    }

    pub async fn get_current_media_info(&self) -> Option<MediaInfoResponse> {
        let mut status = self.vlc.read_status(false).await?;
        if !status.active {
            return None;
        }
        let mut detected = DetectedMediaInfo::default();

        if status.media_type == "audio" {
            let (cover, target, corrected) = tokio::join!(
                self.artwork.resolve(&status),
                self.music.override_target_for(&status),
                self.music.corrected_tags_for(&status),
            );
            if let Some(c) = cover {
                detected.content_image_url = Some(c);
            }
            detected.content_type = Some("audio".into());
            if let Some(t) = target {
                detected.override_key = Some(t.key);
                detected.override_active = Some(t.active);
                detected.override_binding = Some(t.kind);
            }
            if let Some(c) = corrected {
                detected.content_name_source = Some(c.source);
                if c.title.is_some() || c.artist.is_some() {
                    detected.content_metadata = Some(ContentMetadata {
                        clean_title: c.title,
                        artist: c.artist,
                        ..Default::default()
                    });
                }
            }
        } else if status.media_type == "video" {
            if let Some(res) = self.catalog.resolve(&status).await {
                if let Some(poster) = res.poster {
                    detected.content_image_url = Some(poster);
                }
                detected.content_type = Some(if res.media_kind == "tv" {
                    "tv_show".into()
                } else {
                    "movie".into()
                });
                detected.content_metadata = Some(ContentMetadata {
                    clean_title: Some(res.title),
                    season: res.season,
                    episode: res.episode,
                    ..Default::default()
                });
            }
            if let Some(t) = self.catalog.override_target_for(&status) {
                detected.override_key = Some(t.key);
                detected.override_active = Some(t.active);
                detected.override_binding = Some(t.kind);
            }
        }

        let content_src = detected.content_image_url.clone();
        if content_src.is_some() {
            detected.content_image_source_url = content_src.clone();
        }
        let art_src = status.media.artwork_url.clone();

        let (proxied_art, proxied_content) = tokio::join!(
            async {
                match art_src.as_deref() {
                    Some(u) => self.image_proxy.get_image_as_data_url(u).await,
                    None => None,
                }
            },
            async {
                match content_src.as_deref() {
                    Some(u) => self.image_proxy.get_image_as_data_url(u).await,
                    None => None,
                }
            }
        );

        if let Some(data_url) = proxied_art {
            status.media.artwork_url = Some(data_url);
        }
        if let Some(data_url) = proxied_content {
            detected.content_image_url = Some(data_url);
        }

        Some(MediaInfoResponse { status, detected })
    }
}

// ─── PresenceLoop ──────────────────────────────────────────────────────────

struct LoopData {
    timeline: Timeline,
    last_sent_key: Option<String>,
    presence_cleared: bool,
    vlc_miss_streak: u32,
}

pub struct PresenceLoop {
    config: Arc<ConfigService>,
    discord: Arc<DiscordClient>,
    vlc: Arc<VlcClient>,
    presence: Arc<PresenceService>,
    running: AtomicBool,
    generation: AtomicU64,
    wake: Notify,
    tick_lock: AsyncMutex<()>,
    data: Mutex<LoopData>,
    last_presence: Mutex<LastSentPresence>,
}

impl PresenceLoop {
    pub fn new(
        config: Arc<ConfigService>,
        discord: Arc<DiscordClient>,
        vlc: Arc<VlcClient>,
        presence: Arc<PresenceService>,
    ) -> Arc<Self> {
        let lp = Arc::new(Self {
            config: config.clone(),
            discord,
            vlc,
            presence,
            running: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            wake: Notify::new(),
            tick_lock: AsyncMutex::new(()),
            data: Mutex::new(LoopData {
                timeline: Timeline::new(),
                last_sent_key: None,
                presence_cleared: false,
                vlc_miss_streak: 0,
            }),
            last_presence: Mutex::new(LastSentPresence::Unknown),
        });

        // Subscribe to config changes so settings changes take effect immediately
        let lp_clone = lp.clone();
        let mut rx = config.subscribe();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(key) => {
                        if matches!(
                            key.as_str(),
                            "layoutPreset"
                                | "videoLayoutPreset"
                                | "hideWhenPaused"
                                | "largeImage"
                                | "playingImage"
                                | "pausedImage"
                                | "rpcEnabled"
                                | "rpcDisabledUntil"
                        ) {
                            lp_clone.force_next_update();
                            lp_clone.wake_loop();
                        } else if matches!(key.as_str(), "presenceUpdateInterval" | "vlc") {
                            lp_clone.wake_loop();
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        lp_clone.force_next_update();
                        lp_clone.wake_loop();
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        lp
    }

    pub fn force_next_update(&self) {
        self.data.lock().unwrap().last_sent_key = None;
    }

    pub fn wake_loop(&self) {
        self.data.lock().unwrap().vlc_miss_streak = 0;
        self.wake.notify_one();
    }

    pub fn get_last_presence(&self) -> LastSentPresence {
        self.last_presence.lock().unwrap().clone()
    }

    pub fn start(self: &Arc<Self>) -> bool {
        if self.running.swap(true, Ordering::SeqCst) {
            return true;
        }
        let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.data.lock().unwrap().vlc_miss_streak = 0;

        let discord = self.discord.clone();
        tokio::spawn(async move {
            let _ = discord.connect().await;
        });

        logger::info("Starting Discord presence update loop");
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                if !me.running.load(Ordering::SeqCst) || me.generation.load(Ordering::SeqCst) != gen {
                    break;
                }
                me.update_presence(false).await;

                if !me.running.load(Ordering::SeqCst) || me.generation.load(Ordering::SeqCst) != gen {
                    break;
                }
                let delay = me.next_poll_delay();
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = me.wake.notified() => {}
                }
            }
        });

        true
    }

    pub fn stop(&self) {
        logger::info("Stopping Discord presence update loop");
        self.running.store(false, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.wake.notify_waiters();

        {
            let mut d = self.data.lock().unwrap();
            d.last_sent_key = None;
            d.presence_cleared = false;
            d.vlc_miss_streak = 0;
            d.timeline.reset();
        }
        *self.last_presence.lock().unwrap() = LastSentPresence::Cleared {
            reason: "loop-stopped".into(),
        };

        let discord = self.discord.clone();
        tokio::spawn(async move {
            let _ = discord.clear().await;
        });
    }

    fn next_poll_delay(&self) -> Duration {
        let base = self
            .config
            .get_all()
            .presence_update_interval
            .clamp(500, 10_000);
        let streak = self.data.lock().unwrap().vlc_miss_streak;
        if streak == 0 {
            return Duration::from_millis(base);
        }
        let mult = 1u64 << streak.min(3);
        Duration::from_millis((base.saturating_mul(mult)).min(MAX_IDLE_BACKOFF_MS))
    }

    pub async fn update_presence(&self, force: bool) -> bool {
        let _guard = self.tick_lock.lock().await;
        let gen = self.generation.load(Ordering::SeqCst);

        if force {
            self.data.lock().unwrap().vlc_miss_streak = 0;
        }

        if !self.discord.is_rpc_enabled() {
            self.data.lock().unwrap().vlc_miss_streak = 0;
            return self.push_clear("rpc-disabled", gen).await;
        }

        let is_connected = self.discord.is_connected();
        if !is_connected {
            self.data.lock().unwrap().last_sent_key = None;
        }

        let Some(vlc_status) = self.vlc.read_status(force).await else {
            self.data.lock().unwrap().vlc_miss_streak += 1;
            return self.push_clear("vlc-unavailable", gen).await;
        };
        if self.generation.load(Ordering::SeqCst) != gen {
            return false;
        }

        let (window, key, skip, hide_paused) = {
            let mut d = self.data.lock().unwrap();
            d.vlc_miss_streak = 0;
            let w = d.timeline.update(&vlc_status, now_ms());
            if vlc_status.status == "paused" && self.config.get_all().hide_when_paused {
                (w, String::new(), false, true)
            } else {
                let k = presence_key(&vlc_status, d.timeline.current_epoch());
                let skip = !force && is_connected && d.last_sent_key.as_deref() == Some(k.as_str());
                (w, k, skip, false)
            }
        };

        if hide_paused {
            return self.push_clear("playback-paused", gen).await;
        }

        if skip {
            return true;
        }

        let Some(presence_data) = self.presence.build_presence(Some(&vlc_status), window).await
        else {
            return self.push_clear("playback-stopped", gen).await;
        };
        if self.generation.load(Ordering::SeqCst) != gen {
            return false;
        }

        let sent = self.discord.update(&presence_data).await;
        if self.generation.load(Ordering::SeqCst) != gen {
            return false;
        }

        if sent {
            {
                let mut d = self.data.lock().unwrap();
                d.last_sent_key = Some(key);
                d.presence_cleared = false;
            }
            let app_name = self.discord.application_name().await;
            *self.last_presence.lock().unwrap() = LastSentPresence::Sent {
                presence: presence_data,
                sent_at: now_ms(),
                application_name: app_name,
            };
        }
        sent
    }

    async fn push_clear(&self, reason: &str, gen: u64) -> bool {
        if self.generation.load(Ordering::SeqCst) != gen {
            return false;
        }

        let already_cleared = {
            let mut d = self.data.lock().unwrap();
            d.last_sent_key = None;
            d.timeline.reset();
            d.presence_cleared
        };

        *self.last_presence.lock().unwrap() = LastSentPresence::Cleared {
            reason: reason.into(),
        };

        if already_cleared {
            return true;
        }

        let cleared = self.discord.clear().await;
        if self.generation.load(Ordering::SeqCst) != gen {
            return false;
        }
        self.data.lock().unwrap().presence_cleared = cleared;
        cleared
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pads_single_char_and_truncates_long_text() {
        assert_eq!(format_discord_text("", 128), "");
        assert_eq!(format_discord_text("A", 128), "A\u{200b}");
        assert_eq!(format_discord_text("OK", 128), "OK");
        let long = "x".repeat(140);
        let out = format_discord_text(&long, 128);
        assert_eq!(out.chars().count(), 128);
        assert!(out.ends_with("..."));
    }

    #[test]
    fn large_image_rejects_local_file_urls() {
        assert_eq!(
            large_image_for("logo", &[Some("file:///C:/art.jpg"), Some("https://img.example/a.png")]),
            "https://img.example/a.png"
        );
        assert_eq!(
            large_image_for("logo", &[Some("file:///C:/art.jpg"), None]),
            "logo"
        );
    }
}
