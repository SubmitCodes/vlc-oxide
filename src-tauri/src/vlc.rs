use crate::config::ConfigService;
use crate::logger;
use crate::models::{VideoInfo, VlcConfig, VlcConnectionStatus, VlcMedia, VlcPlayback, VlcStatus};
use base64::Engine;
use once_cell::sync::Lazy;
use rand::Rng;
use regex::Regex;
use reqwest::Client as HttpClient;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static EXT_PATTERN: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\.[a-z0-9]{2,4}$").unwrap());
static RESOLUTION_PATTERN: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(\d+)x(\d+)$").unwrap());

fn strip_extension(filename: &str) -> String {
    EXT_PATTERN.replace(filename, "").to_string()
}

pub fn detect_video_stream(category: &serde_json::Map<String, Value>) -> (bool, Option<VideoInfo>) {
    for (key, stream) in category {
        if key == "meta" {
            continue;
        }
        if let Some(obj) = stream.as_object() {
            for val in obj.values() {
                if let Some(s) = val.as_str() {
                    if let Some(caps) = RESOLUTION_PATTERN.captures(s) {
                        if let (Ok(w), Ok(h)) = (caps[1].parse::<u32>(), caps[2].parse::<u32>()) {
                            return (
                                true,
                                Some(VideoInfo {
                                    width: w,
                                    height: h,
                                }),
                            );
                        }
                    }
                }
            }
        }
    }
    (false, None)
}

struct VlcCacheState {
    last_raw: String,
    last_status: Option<VlcStatus>,
    last_fetch_at: Option<Instant>,
    last_log_state: String,
}

pub struct VlcClient {
    config: Arc<ConfigService>,
    http: HttpClient,
    cache: Mutex<VlcCacheState>,
}

impl VlcClient {
    pub fn new(config: Arc<ConfigService>) -> Arc<Self> {
        let http = HttpClient::builder()
            .pool_max_idle_per_host(2)
            .no_proxy()
            .build()
            .expect("build VLC HTTP client");

        Arc::new(Self {
            config,
            http,
            cache: Mutex::new(VlcCacheState {
                last_raw: String::new(),
                last_status: None,
                last_fetch_at: None,
                last_log_state: String::new(),
            }),
        })
    }

    pub fn invalidate_cache(&self) {
        if let Ok(mut c) = self.cache.lock() {
            c.last_raw.clear();
            c.last_fetch_at = None;
            c.last_log_state.clear();
        }
    }

    fn log_transition(&self, state: &str, level: &str, msg: &str) {
        let should_log = {
            let mut c = self.cache.lock().unwrap();
            if c.last_log_state == state {
                false
            } else {
                c.last_log_state = state.to_string();
                true
            }
        };
        if should_log {
            logger::log(level, msg);
        }
    }

    fn auth_header(password: &str) -> String {
        let raw = format!(":{password}");
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(raw.as_bytes())
        )
    }

    fn timeout(&self) -> Duration {
        let ms = self.config.get_all().status_timeout.clamp(500, 10_000);
        Duration::from_millis(ms)
    }

    pub async fn read_status(&self, force_update: bool) -> Option<VlcStatus> {
        let vlc_cfg = self.config.get_vlc();
        if !vlc_cfg.http_enabled {
            self.log_transition("disabled", "warn", "VLC HTTP interface is not enabled");
            return None;
        }

        if !force_update {
            let c = self.cache.lock().unwrap();
            if let (Some(status), Some(at)) = (&c.last_status, c.last_fetch_at) {
                if at.elapsed() < Duration::from_millis(250) {
                    return Some(status.clone());
                }
            }
        }

        let url = format!("http://127.0.0.1:{}/requests/status.json", vlc_cfg.http_port);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", Self::auth_header(&vlc_cfg.http_password))
            .header("Accept", "application/json")
            .timeout(self.timeout())
            .send()
            .await;

        let response = match resp {
            Ok(r) => r,
            Err(err) => {
                if err.is_timeout() {
                    self.log_transition("timeout", "warn", "Connection to VLC timed out");
                } else if err.is_connect() {
                    self.log_transition(
                        "not-running",
                        "info",
                        "VLC is not running or HTTP interface is not accessible",
                    );
                } else {
                    self.log_transition(
                        "unknown-error",
                        "warn",
                        &format!("Error reading VLC status: {err}"),
                    );
                }
                return None;
            }
        };

        let status_code = response.status().as_u16();
        if status_code != 200 {
            match status_code {
                404 => self.log_transition(
                    "http-404",
                    "warn",
                    "VLC HTTP endpoint not found (404): interface may be misconfigured",
                ),
                401 => self.log_transition(
                    "http-401",
                    "error",
                    "VLC HTTP authentication failed (401): check HTTP password",
                ),
                other => self.log_transition(
                    &format!("http-{other}"),
                    "error",
                    &format!("Failed to get VLC status: HTTP {other}"),
                ),
            }
            return None;
        }

        let content = match response.text().await {
            Ok(t) => t,
            Err(err) => {
                self.log_transition(
                    "body-error",
                    "warn",
                    &format!("Error reading VLC status body: {err}"),
                );
                return None;
            }
        };

        self.log_transition("connected", "info", "Connected to VLC HTTP interface");

        {
            let mut c = self.cache.lock().unwrap();
            c.last_fetch_at = Some(Instant::now());
            if !force_update && c.last_raw == content {
                if let Some(cached) = &c.last_status {
                    return Some(cached.clone());
                }
            }
        }

        let raw: Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(_) => {
                self.log_transition("syntax-error", "error", "Invalid JSON in VLC response");
                return None;
            }
        };

        let parsed = convert_vlc_status(&raw);
        {
            let mut c = self.cache.lock().unwrap();
            c.last_raw = content;
            c.last_status = Some(parsed.clone());
        }
        Some(parsed)
    }

    pub async fn get_current_file_uri(&self) -> Option<String> {
        let vlc_cfg = self.config.get_vlc();
        if !vlc_cfg.http_enabled {
            return None;
        }

        let url = format!(
            "http://127.0.0.1:{}/requests/playlist.json",
            vlc_cfg.http_port
        );
        let response = self
            .http
            .get(&url)
            .header("Authorization", Self::auth_header(&vlc_cfg.http_password))
            .header("Accept", "application/json")
            .timeout(self.timeout())
            .send()
            .await
            .ok()?;

        if !response.status().is_success() {
            return None;
        }

        let raw: Value = response.json().await.ok()?;
        find_current_playlist_uri(&raw)
    }

    pub async fn check_vlc_status(&self) -> VlcConnectionStatus {
        let vlc_cfg = self.config.get_vlc();
        if !vlc_cfg.http_enabled {
            return VlcConnectionStatus {
                is_running: false,
                reason: "not-configured".into(),
            };
        }

        let url = format!("http://127.0.0.1:{}/requests/status.json", vlc_cfg.http_port);
        match self
            .http
            .get(&url)
            .header("Authorization", Self::auth_header(&vlc_cfg.http_password))
            .header("Accept", "application/json")
            .timeout(self.timeout())
            .send()
            .await
        {
            Ok(resp) => match resp.status().as_u16() {
                200 => VlcConnectionStatus {
                    is_running: true,
                    reason: "running".into(),
                },
                401 => VlcConnectionStatus {
                    is_running: false,
                    reason: "auth-failed".into(),
                },
                404 => VlcConnectionStatus {
                    is_running: false,
                    reason: "misconfigured-endpoint".into(),
                },
                _ => VlcConnectionStatus {
                    is_running: false,
                    reason: "unexpected-status".into(),
                },
            },
            Err(err) => {
                let reason = if err.is_timeout() {
                    "timeout"
                } else if err.is_connect() {
                    "not-running"
                } else {
                    "unknown-error"
                };
                VlcConnectionStatus {
                    is_running: false,
                    reason: reason.into(),
                }
            }
        }
    }
}

fn value_as_i64(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

fn value_as_f64(v: Option<&Value>, default: f64) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(default),
        Some(Value::String(s)) => s.parse::<f64>().unwrap_or(default),
        _ => default,
    }
}

fn non_empty_str<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
}

pub fn convert_vlc_status(raw: &Value) -> VlcStatus {
    let state = raw
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("stopped")
        .to_string();
    let time = value_as_i64(raw.get("time"));
    let length = value_as_i64(raw.get("length"));
    let position = value_as_f64(raw.get("position"), 0.0);
    let rate = value_as_f64(raw.get("rate"), 1.0);
    let plid = raw
        .get("currentplid")
        .and_then(|v| v.as_i64())
        .filter(|&id| id >= 0);

    let category = raw
        .get("information")
        .and_then(|v| v.get("category"))
        .and_then(|v| v.as_object());

    let (is_video, video_info) = category
        .map(detect_video_stream)
        .unwrap_or((false, None));

    let mut media = VlcMedia::default();
    if let Some(meta) = category
        .and_then(|c| c.get("meta"))
        .and_then(|m| m.as_object())
    {
        let title = non_empty_str(meta, "title")
            .or_else(|| non_empty_str(meta, "showName"))
            .or_else(|| non_empty_str(meta, "movie_name"))
            .or_else(|| non_empty_str(meta, "anime_name"))
            .map(str::to_string)
            .or_else(|| non_empty_str(meta, "filename").map(strip_extension))
            .unwrap_or_else(|| "Unknown".to_string());

        media.title = Some(title);
        media.artist = Some(
            meta.get("artist")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        );
        media.album = Some(
            meta.get("album")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        );

        let local_art = non_empty_str(meta, "artwork_url").map(str::to_string);
        if let Some(cover_url) = non_empty_str(meta, "X-COVER-URL") {
            let expired = non_empty_str(meta, "X-EXPIRY-DATE")
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp_millis() < chrono::Utc::now().timestamp_millis())
                .unwrap_or(false);
            media.artwork_url = if expired {
                local_art
            } else {
                Some(cover_url.to_string())
            };
        } else {
            media.artwork_url = local_art;
        }
    }

    VlcStatus {
        active: state != "stopped",
        status: state,
        timestamp: chrono::Utc::now().timestamp(),
        plid,
        playback: VlcPlayback {
            position,
            time,
            duration: length,
            rate,
        },
        media_type: if is_video { "video" } else { "audio" }.to_string(),
        media,
        video_info,
    }
}

fn find_current_playlist_uri(item: &Value) -> Option<String> {
    if item.get("current").and_then(|v| v.as_str()) == Some("current") {
        return item
            .get("uri")
            .and_then(|v| v.as_str())
            .map(str::to_string);
    }
    if let Some(children) = item.get("children").and_then(|v| v.as_array()) {
        for child in children {
            if let Some(uri) = find_current_playlist_uri(child) {
                return Some(uri);
            }
        }
    }
    None
}

// ─── vlcrc parser & writer ─────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVlcHttpConfig {
    pub http_port: u16,
    pub http_password: Option<String>,
    pub http_enabled: bool,
}

pub fn vlcrc_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        dirs::config_dir().map(|d| d.join("vlc").join("vlcrc"))
    }
    #[cfg(target_os = "macos")]
    {
        dirs::home_dir().map(|h| h.join("Library/Preferences/org.videolan.vlc/vlcrc"))
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        dirs::config_dir().map(|d| d.join("vlc").join("vlcrc"))
    }
}

pub fn parse_vlc_config(content: &str) -> ParsedVlcHttpConfig {
    let mut section = String::new();
    let mut settings: Vec<(String, String, String)> = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            if let Some(end) = rest.find(']') {
                let name = rest[..end].trim();
                if !name.is_empty() {
                    section = name.to_string();
                    continue;
                }
            }
        }
        if let Some(eq) = line.find('=') {
            let key = line[..eq].trim().to_string();
            let val = line[eq + 1..].trim().to_string();
            settings.push((section.clone(), key, val));
        }
    }

    let find = |sec: &str, key: &str| -> Option<String> {
        settings
            .iter()
            .find(|(s, k, v)| s == sec && k == key && !v.is_empty())
            .map(|(_, _, v)| v.clone())
    };

    let http_port = find("core", "http-port")
        .or_else(|| find("http", "port"))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(8080);

    let http_password = find("lua", "http-password").or_else(|| find("http", "password"));

    let extra_intf = find("core", "extraintf");
    let main_intf = find("core", "intf");
    let http_enabled = extra_intf
        .as_deref()
        .map(|v| v.split(',').any(|p| p.trim() == "http"))
        .unwrap_or(false)
        || main_intf.as_deref() == Some("http");

    ParsedVlcHttpConfig {
        http_port,
        http_password,
        http_enabled,
    }
}

pub fn read_vlc_config_file(config: &ConfigService) -> Option<VlcConfig> {
    let path = vlcrc_path()?;
    let content = fs::read_to_string(&path).ok()?;
    let parsed = parse_vlc_config(&content);
    Some(VlcConfig {
        http_port: parsed.http_port,
        http_password: parsed
            .http_password
            .unwrap_or_else(|| config.get_vlc().http_password),
        http_enabled: parsed.http_enabled,
    })
}

pub fn sync_vlc_config(config: &ConfigService, vlc: &VlcClient) {
    if let Some(file_cfg) = read_vlc_config_file(config) {
        if file_cfg != config.get_vlc() {
            logger::info(format!(
                "VLC configuration synced from vlcrc (port={}, enabled={})",
                file_cfg.http_port, file_cfg.http_enabled
            ));
            config.set_vlc(file_cfg);
            vlc.invalidate_cache();
        }
    }
}

pub fn get_vlc_config(config: &ConfigService, vlc: &VlcClient) -> VlcConfig {
    if let Some(file_cfg) = read_vlc_config_file(config) {
        if file_cfg != config.get_vlc() {
            config.set_vlc(file_cfg.clone());
            vlc.invalidate_cache();
        }
        return file_cfg;
    }
    config.get_vlc()
}

fn generate_password(len: usize) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::rng();
    (0..len)
        .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
        .collect()
}

pub fn setup_vlc_config(
    config_service: &ConfigService,
    vlc: &VlcClient,
    mut cfg: VlcConfig,
) -> bool {
    let Some(path) = vlcrc_path() else {
        logger::error("VLC config path not determined");
        return false;
    };

    if let Some(parent) = path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
    }

    if cfg.http_enabled && cfg.http_password.is_empty() {
        cfg.http_password = generate_password(12);
        logger::info("Generated random HTTP password for VLC");
    }

    let mut lines: Vec<String> = match fs::read_to_string(&path) {
        Ok(existing) => existing.lines().map(str::to_string).collect(),
        Err(_) => {
            let mut fresh = vec![
                "# VLC Configuration File".into(),
                "# Configured by VLC Discord RP".into(),
                String::new(),
                "[core]".into(),
                format!("http-port={}", cfg.http_port),
            ];
            if cfg.http_enabled {
                fresh.push("extraintf=http".into());
            }
            fresh.push(String::new());
            fresh.push("[lua]".into());
            if !cfg.http_password.is_empty() {
                fresh.push(format!("http-password={}", cfg.http_password));
            }
            if fs::write(&path, fresh.join("\n")).is_err() {
                return false;
            }
            config_service.set_vlc(cfg);
            vlc.invalidate_cache();
            return true;
        }
    };

    let is_section = |line: &str, name: &str| -> bool {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix('[') {
            if let Some(end) = rest.find(']') {
                return rest[..end].trim() == name;
            }
        }
        false
    };

    if !lines.iter().any(|l| is_section(l, "lua")) {
        lines.push("[lua]".into());
    }
    if !lines.iter().any(|l| is_section(l, "core")) {
        lines.push("[core]".into());
    }

    // Port
    if let Some(idx) = lines
        .iter()
        .position(|l| l.starts_with("http-port="))
        .or_else(|| lines.iter().position(|l| l.starts_with("#http-port=")))
    {
        lines[idx] = format!("http-port={}", cfg.http_port);
    } else if let Some(core_idx) = lines.iter().position(|l| is_section(l, "core")) {
        lines.insert(core_idx + 1, format!("http-port={}", cfg.http_port));
    }

    // Password
    if !cfg.http_password.is_empty() {
        if let Some(idx) = lines
            .iter()
            .position(|l| l.starts_with("http-password="))
            .or_else(|| lines.iter().position(|l| l.starts_with("#http-password=")))
        {
            lines[idx] = format!("http-password={}", cfg.http_password);
        } else if let Some(lua_idx) = lines.iter().position(|l| is_section(l, "lua")) {
            lines.insert(lua_idx + 1, format!("http-password={}", cfg.http_password));
        }
    }

    // extraintf
    let active_idx = lines.iter().position(|l| l.starts_with("extraintf="));
    let commented_idx = lines.iter().position(|l| l.starts_with("#extraintf="));
    if cfg.http_enabled {
        if let Some(idx) = active_idx {
            let current = lines[idx].clone();
            if !current.contains("http") {
                let rhs = current.split_once('=').map(|(_, r)| r).unwrap_or("");
                lines[idx] = if rhs.is_empty() {
                    "extraintf=http".into()
                } else {
                    format!("extraintf={rhs},http")
                };
            }
        } else if let Some(idx) = commented_idx {
            let rhs = lines[idx].trim_start_matches("#extraintf=");
            lines[idx] = if rhs.is_empty() {
                "extraintf=http".into()
            } else {
                format!("extraintf={rhs},http")
            };
        } else if let Some(core_idx) = lines.iter().position(|l| is_section(l, "core")) {
            let insert_at = lines
                .iter()
                .position(|l| l.starts_with("http-port=") || l.starts_with("#http-port="))
                .filter(|&p| p > core_idx)
                .map(|p| p + 1)
                .unwrap_or(core_idx + 1);
            lines.insert(insert_at, "extraintf=http".into());
        }
    } else if let Some(idx) = active_idx {
        let current = lines[idx].clone();
        if current.contains("http") {
            let rhs = current.split_once('=').map(|(_, r)| r).unwrap_or("");
            let remaining: Vec<&str> = rhs
                .split(',')
                .map(str::trim)
                .filter(|&x| !x.is_empty() && x != "http")
                .collect();
            lines[idx] = if remaining.is_empty() {
                format!("#{current}")
            } else {
                format!("extraintf={}", remaining.join(","))
            };
        }
    }

    if let Err(err) = fs::write(&path, lines.join("\n")) {
        logger::error(format!("Error writing vlcrc: {err}"));
        return false;
    }

    config_service.set_vlc(cfg);
    vlc.invalidate_cache();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_active_and_commented_vlcrc_correctly() {
        let defaults = "[core]\n#http-port=8080\n#extraintf=\n[lua]\n#http-password=\n";
        let parsed = parse_vlc_config(defaults);
        assert!(!parsed.http_enabled);
        assert_eq!(parsed.http_port, 8080);
        assert_eq!(parsed.http_password, None);

        let configured =
            "[core] # core program\nhttp-port=9080\nextraintf=rc,http\n[lua] # Lua interpreter\nhttp-password=secret123\n";
        let parsed2 = parse_vlc_config(configured);
        assert!(parsed2.http_enabled);
        assert_eq!(parsed2.http_port, 9080);
        assert_eq!(parsed2.http_password.as_deref(), Some("secret123"));
    }

    #[test]
    fn detects_video_resolution_regardless_of_vlc_language() {
        let raw: Value = serde_json::json!({
            "state": "playing",
            "time": 42,
            "length": 1400,
            "position": 0.03,
            "rate": 1,
            "currentplid": 5,
            "information": {
                "category": {
                    "Stream 0": { "Tipo": "Vídeo", "Resolución_de_vídeo": "1920x1080" },
                    "meta": { "filename": "Akira.1988.mkv" }
                }
            }
        });
        let status = convert_vlc_status(&raw);
        assert_eq!(status.media_type, "video");
        assert_eq!(
            status.video_info,
            Some(VideoInfo {
                width: 1920,
                height: 1080
            })
        );
        assert_eq!(status.media.title.as_deref(), Some("Akira.1988"));
    }
}
