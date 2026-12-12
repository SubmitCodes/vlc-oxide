use crate::config::ConfigService;
use crate::logger;
use crate::models::{FileMetadata, VlcMedia, VlcStatus};
use crate::vlc::VlcClient;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::task::JoinSet;
use url::Url;

const MAX_STORED_FILE_METADATA: usize = 500;
const MAX_CACHED_OUTCOMES: usize = 32;
const UPLOAD_TIMEOUT_SECS: u64 = 15;
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const APP_NAME: &str = "VLC-Oxide";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoverOutcome {
    Published(String),
    PublishFailed,
    NoArtwork,
}

pub fn cover_key(media: &VlcMedia) -> String {
    let artist = media
        .artist
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");
    if let Some(album) = media.album.as_deref().filter(|s| !s.is_empty()) {
        format!("audio:{artist}|{album}")
    } else {
        let title = media
            .title
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown");
        format!("audio:{artist}|{title}")
    }
}

fn is_usable_url(value: &str) -> bool {
    match Url::parse(value.trim()) {
        Ok(url) => matches!(url.scheme(), "http" | "https"),
        Err(_) => false,
    }
}

fn is_expired(expiry_str: &str, now: DateTime<Utc>) -> bool {
    if expiry_str.is_empty() {
        return true;
    }
    match DateTime::parse_from_rfc3339(expiry_str) {
        Ok(dt) => dt.with_timezone(&Utc) < now,
        Err(_) => true,
    }
}

fn mime_for_filename(filename: &str) -> &'static str {
    match filename
        .rsplit('.')
        .next()
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        _ => "image/jpeg",
    }
}

fn temp_file_expiry(expiry_hours: u32) -> u32 {
    *[1, 6, 24, 48]
        .iter()
        .filter(|&&h| h <= expiry_hours)
        .last()
        .unwrap_or(&1)
}

pub fn vlc_uri_to_file_path(uri: &str) -> Option<String> {
    if !uri.starts_with("file://") {
        return None;
    }
    Url::parse(uri)
        .ok()
        .and_then(|u| u.to_file_path().ok())
        .map(|p| p.to_string_lossy().to_string())
}

// ─── CoverStore ────────────────────────────────────────────────────────────

pub struct CoverStore {
    config: Arc<ConfigService>,
}

impl CoverStore {
    pub fn new(config: Arc<ConfigService>) -> Arc<Self> {
        Arc::new(Self { config })
    }

    fn normalize_file_path(file_path: &str) -> String {
        file_path.replace('\\', "/").to_lowercase()
    }

    pub fn read_metadata_tags(&self, file_path: &str) -> Option<FileMetadata> {
        let key = Self::normalize_file_path(file_path);
        self.config.get_file_metadata().get(&key).cloned()
    }

    pub async fn write_metadata_tags(&self, file_path: &str, tags: FileMetadata) -> bool {
        if tokio::fs::metadata(file_path).await.is_err() {
            logger::error("Cover metadata target file not found");
            return false;
        }
        let key = Self::normalize_file_path(file_path);
        let mut map = self.config.get_file_metadata();
        let now = Utc::now();

        map.retain(|k, v| k == &key || !is_expired(&v.expiry_date, now));
        map.insert(key, tags);

        if map.len() > MAX_STORED_FILE_METADATA {
            let overflow = map.len() - MAX_STORED_FILE_METADATA;
            let drop_keys: Vec<String> = map.keys().take(overflow).cloned().collect();
            for k in drop_keys {
                map.remove(&k);
            }
        }

        self.config.set_file_metadata(map);
        true
    }

    pub fn clear_all(&self) -> usize {
        let count = self.config.get_file_metadata().len();
        self.config.set_file_metadata(HashMap::new());
        count
    }

    pub fn cleanup_expired(&self) -> usize {
        let mut map = self.config.get_file_metadata();
        let before = map.len();
        let now = Utc::now();
        map.retain(|_, v| !is_expired(&v.expiry_date, now));
        let removed = before.saturating_sub(map.len());
        if removed > 0 {
            self.config.set_file_metadata(map);
            logger::info(format!("Cleaned up {removed} expired metadata entries"));
        }
        removed
    }
}

// ─── CoverUploader ─────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct UploadJsonResp {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    files: Vec<UploadJsonFile>,
}

#[derive(Deserialize)]
struct UploadJsonFile {
    #[serde(default)]
    url: String,
}

pub struct CoverUploader {
    http: reqwest::Client,
    user_agent: String,
}

impl CoverUploader {
    pub fn new(http: reqwest::Client) -> Arc<Self> {
        Arc::new(Self {
            http,
            user_agent: format!("{APP_NAME}/{APP_VERSION}"),
        })
    }

    pub async fn upload_image(
        self: &Arc<Self>,
        bytes: Vec<u8>,
        filename: String,
        expiry_hours: u32,
    ) -> Option<String> {
        let size = bytes.len();
        let data = Arc::new(bytes);
        let mime = mime_for_filename(&filename);

        let mut set: JoinSet<Option<(&'static str, String)>> = JoinSet::new();

        // 1. x0.at (max 512 MB)
        if size <= 512 * 1024 * 1024 {
            let http = self.http.clone();
            let ua = self.user_agent.clone();
            let d = data.clone();
            let f = filename.clone();
            set.spawn(async move {
                let res = tokio::time::timeout(
                    Duration::from_secs(UPLOAD_TIMEOUT_SECS),
                    upload_x0(&http, &ua, &d, &f, mime),
                )
                .await;
                res.ok().flatten().map(|u| ("x0.at", u))
            });
        }

        // 2. catbox.moe (max 200 MB)
        if size <= 200 * 1024 * 1024 {
            let http = self.http.clone();
            let ua = self.user_agent.clone();
            let d = data.clone();
            let f = filename.clone();
            set.spawn(async move {
                let res = tokio::time::timeout(
                    Duration::from_secs(UPLOAD_TIMEOUT_SECS),
                    upload_catbox(&http, &ua, &d, &f, mime),
                )
                .await;
                res.ok().flatten().map(|u| ("catbox.moe", u))
            });
        }

        // 3. uguu.se (max 128 MB)
        if size <= 128 * 1024 * 1024 {
            let http = self.http.clone();
            let ua = self.user_agent.clone();
            let d = data.clone();
            let f = filename.clone();
            set.spawn(async move {
                let res = tokio::time::timeout(
                    Duration::from_secs(UPLOAD_TIMEOUT_SECS),
                    upload_uguu(&http, &ua, &d, &f, mime),
                )
                .await;
                res.ok().flatten().map(|u| ("uguu.se", u))
            });
        }

        // 4. 0x0.st (max 512 MB)
        if size <= 512 * 1024 * 1024 {
            let http = self.http.clone();
            let ua = self.user_agent.clone();
            let d = data.clone();
            let f = filename.clone();
            set.spawn(async move {
                let res = tokio::time::timeout(
                    Duration::from_secs(UPLOAD_TIMEOUT_SECS),
                    upload_0x0(&http, &ua, &d, &f, mime, expiry_hours),
                )
                .await;
                res.ok().flatten().map(|u| ("0x0.st", u))
            });
        }

        // 5. tempfile.org (max 100 MB)
        if size <= 100 * 1024 * 1024 {
            let http = self.http.clone();
            let ua = self.user_agent.clone();
            let d = data.clone();
            let f = filename.clone();
            set.spawn(async move {
                let res = tokio::time::timeout(
                    Duration::from_secs(UPLOAD_TIMEOUT_SECS),
                    upload_tempfile(&http, &ua, &d, &f, mime, expiry_hours),
                )
                .await;
                res.ok().flatten().map(|u| ("tempfile.org", u))
            });
        }

        logger::info(format!(
            "Racing {} upload services: {filename} ({size} bytes)",
            set.len()
        ));

        while let Some(joined) = set.join_next().await {
            if let Ok(Some((host, url))) = joined {
                if is_usable_url(&url) {
                    set.abort_all();
                    logger::info(format!("Upload won by {host}: {url}"));
                    return Some(url);
                }
            }
        }

        logger::error("All upload services failed");
        None
    }

    pub fn generate_metadata_tags(url: &str, days: i64) -> FileMetadata {
        let expiry = (Utc::now() + ChronoDuration::days(days)).to_rfc3339();
        FileMetadata {
            cover_url: url.to_string(),
            app_version: APP_VERSION.to_string(),
            processed_by: APP_NAME.to_string(),
            expiry_date: expiry,
        }
    }

    pub fn parse_metadata_tags(meta: &FileMetadata) -> (Option<String>, bool) {
        let url = if meta.cover_url.is_empty() {
            None
        } else {
            Some(meta.cover_url.clone())
        };
        let expired = is_expired(&meta.expiry_date, Utc::now());
        (url, expired)
    }
}

async fn upload_x0(
    http: &reqwest::Client,
    ua: &str,
    data: &[u8],
    filename: &str,
    mime: &str,
) -> Option<String> {
    let part = Part::bytes(data.to_vec())
        .file_name(filename.to_string())
        .mime_str(mime)
        .ok()?;
    let form = Form::new().part("file", part);
    let resp = http
        .post("https://x0.at/")
        .header("User-Agent", ua)
        .multipart(form)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = resp.text().await.ok()?;
    let trimmed = text.trim();
    trimmed.starts_with("http").then(|| trimmed.to_string())
}

async fn upload_catbox(
    http: &reqwest::Client,
    ua: &str,
    data: &[u8],
    filename: &str,
    mime: &str,
) -> Option<String> {
    let part = Part::bytes(data.to_vec())
        .file_name(filename.to_string())
        .mime_str(mime)
        .ok()?;
    let form = Form::new()
        .text("reqtype", "fileupload")
        .part("fileToUpload", part);
    let resp = http
        .post("https://catbox.moe/user/api.php")
        .header("User-Agent", ua)
        .multipart(form)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = resp.text().await.ok()?;
    let trimmed = text.trim();
    trimmed.starts_with("http").then(|| trimmed.to_string())
}

async fn upload_uguu(
    http: &reqwest::Client,
    ua: &str,
    data: &[u8],
    filename: &str,
    mime: &str,
) -> Option<String> {
    let part = Part::bytes(data.to_vec())
        .file_name(filename.to_string())
        .mime_str(mime)
        .ok()?;
    let form = Form::new().part("files[]", part);
    let resp = http
        .post("https://uguu.se/upload")
        .header("User-Agent", ua)
        .multipart(form)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let parsed: UploadJsonResp = resp.json().await.ok()?;
    if parsed.success {
        parsed
            .files
            .first()
            .map(|f| f.url.clone())
            .filter(|u| !u.is_empty())
    } else {
        None
    }
}

async fn upload_0x0(
    http: &reqwest::Client,
    ua: &str,
    data: &[u8],
    filename: &str,
    mime: &str,
    expiry_hours: u32,
) -> Option<String> {
    let part = Part::bytes(data.to_vec())
        .file_name(filename.to_string())
        .mime_str(mime)
        .ok()?;
    let form = Form::new()
        .part("file", part)
        .text("expires", expiry_hours.to_string())
        .text("secret", "");
    let resp = http
        .post("https://0x0.st")
        .header("User-Agent", ua)
        .multipart(form)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = resp.text().await.ok()?;
    let trimmed = text.trim();
    trimmed.starts_with("http").then(|| trimmed.to_string())
}

async fn upload_tempfile(
    http: &reqwest::Client,
    ua: &str,
    data: &[u8],
    filename: &str,
    mime: &str,
    expiry_hours: u32,
) -> Option<String> {
    let part = Part::bytes(data.to_vec())
        .file_name(filename.to_string())
        .mime_str(mime)
        .ok()?;
    let form = Form::new()
        .part("files", part)
        .text("expiryHours", temp_file_expiry(expiry_hours).to_string());
    let resp = http
        .post("https://tempfile.org/api/upload/local")
        .header("User-Agent", ua)
        .multipart(form)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let parsed: UploadJsonResp = resp.json().await.ok()?;
    if parsed.success {
        parsed.files.first().map(|f| {
            let trimmed = f.url.trim_end_matches('/');
            format!("{trimmed}/download")
        })
    } else {
        None
    }
}

// ─── CoverResolver ─────────────────────────────────────────────────────────

struct CoverCacheState {
    outcomes: HashMap<String, CoverOutcome>,
    order: VecDeque<String>,
    inflight: HashMap<String, broadcast::Sender<CoverOutcome>>,
}

pub struct CoverResolver {
    vlc: Arc<VlcClient>,
    store: Arc<CoverStore>,
    uploader: Arc<CoverUploader>,
    state: Mutex<CoverCacheState>,
}

impl CoverResolver {
    pub fn new(
        vlc: Arc<VlcClient>,
        store: Arc<CoverStore>,
        uploader: Arc<CoverUploader>,
    ) -> Arc<Self> {
        Arc::new(Self {
            vlc,
            store,
            uploader,
            state: Mutex::new(CoverCacheState {
                outcomes: HashMap::new(),
                order: VecDeque::new(),
                inflight: HashMap::new(),
            }),
        })
    }

    pub fn clear_memory_cache(&self) {
        let mut st = self.state.lock().unwrap();
        st.outcomes.clear();
        st.order.clear();
    }

    pub async fn fetch(&self, status: Option<&VlcStatus>) -> CoverOutcome {
        let Some(status) = status else {
            return CoverOutcome::NoArtwork;
        };
        let key = cover_key(&status.media);

        let rx_opt = {
            let mut st = self.state.lock().unwrap();
            if let Some(outcome) = st.outcomes.get(&key).cloned() {
                st.order.retain(|k| k != &key);
                st.order.push_back(key);
                return outcome;
            }
            if let Some(tx) = st.inflight.get(&key) {
                Some(tx.subscribe())
            } else {
                let (tx, _) = broadcast::channel(1);
                st.inflight.insert(key.clone(), tx);
                None
            }
        };

        if let Some(mut rx) = rx_opt {
            return rx.recv().await.unwrap_or(CoverOutcome::NoArtwork);
        }

        let outcome = self.resolve_uncached(&status.media).await;

        let mut st = self.state.lock().unwrap();
        if outcome != CoverOutcome::PublishFailed {
            st.order.retain(|k| k != &key);
            while st.outcomes.len() >= MAX_CACHED_OUTCOMES {
                if let Some(old) = st.order.pop_front() {
                    st.outcomes.remove(&old);
                } else {
                    break;
                }
            }
            st.outcomes.insert(key.clone(), outcome.clone());
            st.order.push_back(key.clone());
        }
        if let Some(tx) = st.inflight.remove(&key) {
            let _ = tx.send(outcome.clone());
        }

        outcome
    }

    async fn resolve_uncached(&self, media: &VlcMedia) -> CoverOutcome {
        let file_uri = self.vlc.get_current_file_uri().await;

        if let (Some(uri), Some(_)) = (file_uri.as_deref(), media.artwork_url.as_deref()) {
            if let Some(file_path) = vlc_uri_to_file_path(uri) {
                if let Some(meta) = self.store.read_metadata_tags(&file_path) {
                    let (url_opt, expired) = CoverUploader::parse_metadata_tags(&meta);
                    if let Some(url) = url_opt {
                        if !expired {
                            logger::info(format!("Using existing uploaded cover image: {url}"));
                            return CoverOutcome::Published(url);
                        }
                        logger::info("Existing uploaded cover image has expired, will re-upload");
                    }
                }
            }
        }

        if let Some(artwork_url) = media.artwork_url.as_deref() {
            if artwork_url.starts_with("file://") {
                return self.publish_local_artwork(artwork_url, file_uri.as_deref()).await;
            }
        }

        CoverOutcome::NoArtwork
    }

    async fn publish_local_artwork(&self, artwork_url: &str, file_uri: Option<&str>) -> CoverOutcome {
        let Some(local_path) = vlc_uri_to_file_path(artwork_url) else {
            return CoverOutcome::PublishFailed;
        };

        let bytes = match tokio::fs::read(&local_path).await {
            Ok(b) if !b.is_empty() => b,
            Ok(_) => return CoverOutcome::PublishFailed,
            Err(e) => {
                logger::warn(format!("Could not read local artwork: {e}"));
                return CoverOutcome::PublishFailed;
            }
        };

        let raw_ext = Path::new(&local_path)
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| format!(".{}", s.to_ascii_lowercase()))
            .unwrap_or_else(|| ".jpg".into());

        let ext = match raw_ext.as_str() {
            ".jpg" | ".jpeg" | ".png" | ".webp" | ".gif" | ".bmp" => raw_ext.as_str(),
            _ => ".jpg",
        };

        let ts = Utc::now().timestamp_millis();
        let filename = format!("cover_{ts}{ext}");

        if let Some(uploaded) = self.uploader.upload_image(bytes, filename, 24 * 7).await {
            if let Some(uri) = file_uri {
                if let Some(file_path) = vlc_uri_to_file_path(uri) {
                    let tags = CoverUploader::generate_metadata_tags(&uploaded, 7);
                    self.store.write_metadata_tags(&file_path, tags).await;
                }
            }
            return CoverOutcome::Published(uploaded);
        }

        CoverOutcome::PublishFailed
    }
}
