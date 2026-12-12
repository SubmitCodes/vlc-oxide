use crate::logger;
use base64::Engine;
use reqwest::Client as HttpClient;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use url::Url;

const MAX_ENTRIES: usize = 20;
const MAX_CACHE_BYTES: usize = 12 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const CACHE_TTL: Duration = Duration::from_secs(3600);
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const USER_AGENT: &str = "VLC-Discord-RP (https://github.com/valentin-marquez/vlc-rpc)";

struct CacheEntry {
    key: String,
    data_url: String,
    bytes: usize,
    inserted_at: Instant,
}

struct CacheInner {
    entries: VecDeque<CacheEntry>,
    total_bytes: usize,
}

pub struct ImageProxy {
    http: HttpClient,
    cache: Mutex<CacheInner>,
}

impl ImageProxy {
    pub fn new(http: HttpClient) -> Arc<Self> {
        Arc::new(Self {
            http,
            cache: Mutex::new(CacheInner {
                entries: VecDeque::new(),
                total_bytes: 0,
            }),
        })
    }

    pub async fn clear(&self) {
        let mut inner = self.cache.lock().await;
        inner.entries.clear();
        inner.total_bytes = 0;
    }

    pub async fn get_image_as_data_url(&self, source: &str) -> Option<String> {
        if source.is_empty() {
            return None;
        }
        if source.starts_with("data:") {
            return Some(source.to_string());
        }

        // Check LRU cache first.
        {
            let mut inner = self.cache.lock().await;
            let now = Instant::now();
            if let Some(pos) = inner.entries.iter().position(|e| e.key == source) {
                if now.duration_since(inner.entries[pos].inserted_at) < CACHE_TTL {
                    let entry = inner.entries.remove(pos).unwrap();
                    let out = entry.data_url.clone();
                    inner.entries.push_back(entry);
                    return Some(out);
                } else if let Some(expired) = inner.entries.remove(pos) {
                    inner.total_bytes = inner.total_bytes.saturating_sub(expired.bytes);
                }
            }
        }

        let (bytes, content_type) = if source.starts_with("file://") {
            let parsed = Url::parse(source).ok()?;
            let path = parsed.to_file_path().ok()?;
            let meta = tokio::fs::metadata(&path).await.ok()?;
            if meta.len() as usize > MAX_IMAGE_BYTES {
                return None;
            }
            let buf = tokio::fs::read(&path).await.ok()?;
            let mime = mime_from_name(path.to_string_lossy().as_ref());
            (buf, mime.to_string())
        } else if source.starts_with("http://") || source.starts_with("https://") {
            let resp = self
                .http
                .get(source)
                .header("User-Agent", USER_AGENT)
                .timeout(FETCH_TIMEOUT)
                .send()
                .await
                .ok()?;

            if !resp.status().is_success() {
                return None;
            }
            if let Some(len) = resp.content_length() {
                if len as usize > MAX_IMAGE_BYTES {
                    return None;
                }
            }
            let mime = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
                .unwrap_or_else(|| mime_from_name(source).to_string());

            let buf = resp.bytes().await.ok()?;
            if buf.len() > MAX_IMAGE_BYTES {
                return None;
            }
            (buf.to_vec(), mime)
        } else {
            logger::warn("ImageProxy received unsupported scheme");
            return None;
        };

        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let data_url = format!("data:{content_type};base64,{encoded}");
        let entry_bytes = data_url.len();

        if entry_bytes <= MAX_CACHE_BYTES {
            let mut inner = self.cache.lock().await;
            let now = Instant::now();
            // Drop expired
            let mut i = 0;
            while i < inner.entries.len() {
                if now.duration_since(inner.entries[i].inserted_at) >= CACHE_TTL {
                    if let Some(old) = inner.entries.remove(i) {
                        inner.total_bytes = inner.total_bytes.saturating_sub(old.bytes);
                    }
                } else {
                    i += 1;
                }
            }
            if let Some(pos) = inner.entries.iter().position(|e| e.key == source) {
                if let Some(old) = inner.entries.remove(pos) {
                    inner.total_bytes = inner.total_bytes.saturating_sub(old.bytes);
                }
            }
            while inner.entries.len() >= MAX_ENTRIES
                || (!inner.entries.is_empty() && inner.total_bytes + entry_bytes > MAX_CACHE_BYTES)
            {
                if let Some(oldest) = inner.entries.pop_front() {
                    inner.total_bytes = inner.total_bytes.saturating_sub(oldest.bytes);
                } else {
                    break;
                }
            }
            inner.total_bytes += entry_bytes;
            inner.entries.push_back(CacheEntry {
                key: source.to_string(),
                data_url: data_url.clone(),
                bytes: entry_bytes,
                inserted_at: now,
            });
        }

        Some(data_url)
    }
}

fn mime_from_name(name: &str) -> &'static str {
    let ext = name
        .split('?')
        .next()
        .unwrap_or(name)
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "image/jpeg",
    }
}
