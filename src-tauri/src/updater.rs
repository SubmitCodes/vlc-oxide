use crate::logger;
use crate::models::{UpdateAvailability, UpdateCheckResult, UpdateStatusResponse};
use crate::startup::is_portable;
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tauri_plugin_opener::OpenerExt;

const RELEASES_API_URL: &str = "https://api.github.com/repos/SubmitCodes/vlc-oxide/releases/latest";
const RELEASES_PAGE_URL: &str = "https://github.com/SubmitCodes/vlc-oxide/releases/latest";
const FIRST_CHECK_DELAY_SECS: u64 = 3;
const CHECK_INTERVAL_SECS: u64 = 6 * 60 * 60;
const OPEN_WINDOW_GAP_MS: i64 = 30 * 60 * 1000;
const REQUEST_TIMEOUT_SECS: u64 = 8;

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: Option<String>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn parse_semver(v: &str) -> Option<(u64, u64, u64)> {
    let clean = v.trim().trim_start_matches(['v', 'V']);
    let main = clean.split('-').next()?;
    let mut parts = main.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

pub struct UpdaterService {
    http: reqwest::Client,
    app: AppHandle,
    portable: bool,
    checking: AtomicBool,
    retry_count: AtomicU32,
    last_check_at: AtomicI64,
    availability: Mutex<UpdateAvailability>,
}

impl UpdaterService {
    pub fn new(http: reqwest::Client, app: AppHandle) -> Arc<Self> {
        let portable = is_portable();
        logger::info(format!(
            "Updater initialized (version {}, {})",
            env!("CARGO_PKG_VERSION"),
            if portable { "portable" } else { "setup" }
        ));
        Arc::new(Self {
            http,
            app,
            portable,
            checking: AtomicBool::new(false),
            retry_count: AtomicU32::new(0),
            last_check_at: AtomicI64::new(0),
            availability: Mutex::new(UpdateAvailability::None),
        })
    }

    pub fn start(self: &Arc<Self>) {
        self.last_check_at.store(now_ms(), Ordering::SeqCst);
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(FIRST_CHECK_DELAY_SECS)).await;
            let _ = me.check_now().await;
            let mut interval = tokio::time::interval(Duration::from_secs(CHECK_INTERVAL_SECS));
            interval.tick().await; // consume immediate first tick
            loop {
                interval.tick().await;
                let _ = me.check_now().await;
            }
        });
    }

    pub fn check_on_window_open(self: &Arc<Self>) {
        let last = self.last_check_at.load(Ordering::SeqCst);
        if now_ms() - last < OPEN_WINDOW_GAP_MS {
            return;
        }
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            let _ = me.check_now().await;
        });
    }

    pub fn get_current(&self) -> UpdateAvailability {
        self.availability.lock().unwrap().clone()
    }

    pub fn get_installation_type(&self) -> &'static str {
        if self.portable {
            "portable"
        } else {
            "setup"
        }
    }

    pub fn get_status(&self) -> UpdateStatusResponse {
        UpdateStatusResponse {
            is_portable: self.portable,
            update_check_in_progress: self.checking.load(Ordering::SeqCst),
            retry_count: self.retry_count.load(Ordering::SeqCst),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    fn set_availability(&self, next: UpdateAvailability) {
        let changed = {
            let mut guard = self.availability.lock().unwrap();
            if *guard == next {
                false
            } else {
                *guard = next.clone();
                true
            }
        };
        if changed {
            let _ = self.app.emit("update:availability", next);
        }
    }

    pub async fn check_now(&self) -> UpdateCheckResult {
        if self.checking.swap(true, Ordering::SeqCst) {
            return UpdateCheckResult::Busy;
        }
        self.last_check_at.store(now_ms(), Ordering::SeqCst);

        let ua = format!("vlc-oxide/{}", env!("CARGO_PKG_VERSION"));
        let res = tokio::time::timeout(
            Duration::from_secs(REQUEST_TIMEOUT_SECS),
            self.http
                .get(RELEASES_API_URL)
                .header("User-Agent", ua)
                .header("Accept", "application/vnd.github+json")
                .send(),
        )
        .await;

        let outcome = match res {
            Ok(Ok(resp)) if resp.status().is_success() => match resp.json::<GithubRelease>().await {
                Ok(release) => {
                    self.retry_count.store(0, Ordering::SeqCst);
                    let latest = release
                        .tag_name
                        .unwrap_or_default()
                        .trim()
                        .trim_start_matches(['v', 'V'])
                        .to_string();
                    if is_newer_version(env!("CARGO_PKG_VERSION"), &latest) {
                        logger::info(format!("Update available: {latest}"));
                        self.set_availability(UpdateAvailability::Available {
                            version: latest.clone(),
                        });
                        UpdateCheckResult::Found { version: latest }
                    } else {
                        self.set_availability(UpdateAvailability::None);
                        UpdateCheckResult::UpToDate
                    }
                }
                Err(e) => {
                    self.retry_count.fetch_add(1, Ordering::SeqCst);
                    logger::warn(format!("Failed to parse release metadata: {e}"));
                    UpdateCheckResult::Failed
                }
            },
            Ok(Ok(resp)) => {
                self.retry_count.fetch_add(1, Ordering::SeqCst);
                logger::warn(format!(
                    "Update check returned HTTP {}",
                    resp.status().as_u16()
                ));
                UpdateCheckResult::Failed
            }
            _ => {
                self.retry_count.fetch_add(1, Ordering::SeqCst);
                logger::warn("Update check request failed or timed out");
                UpdateCheckResult::Failed
            }
        };

        self.checking.store(false, Ordering::SeqCst);
        outcome
    }

    pub fn open_release_page(&self) {
        if let Err(e) = self.app.opener().open_url(RELEASES_PAGE_URL, None::<&str>) {
            logger::error(format!("Failed to open release page: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions() {
        assert!(is_newer_version("5.1.0", "5.1.1"));
        assert!(is_newer_version("5.1.0", "v5.2.0"));
        assert!(is_newer_version("5.1.0", "6.0.0"));
        assert!(!is_newer_version("5.1.0", "5.1.0"));
        assert!(!is_newer_version("5.1.0", "5.0.9"));
    }
}
