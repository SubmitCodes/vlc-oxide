use crate::logger;
use crate::models::{OverrideDraft, OverrideListEntry, OverrideSaveResult, SavedOverride};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

const COVER_TIMEOUT_MS: u64 = 5_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OverridesSchema {
    #[serde(default)]
    entries: HashMap<String, SavedOverride>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Reject keys whose identity portion after `prefix:` (before any `|`) is empty.
pub fn has_identity(key: &str) -> bool {
    let Some(sep) = key.find(':') else {
        return false;
    };
    if sep == 0 {
        return false;
    }
    let rest = &key[sep + 1..];
    let identity = rest.split('|').next().unwrap_or("");
    !identity.trim().is_empty()
}

pub fn cover_of_draft(draft: &OverrideDraft) -> Option<&str> {
    match draft {
        OverrideDraft::Video { cover, .. } => cover.as_deref(),
        OverrideDraft::Audio { cover, .. } => Some(cover.as_str()),
        OverrideDraft::UntaggedAudio { cover, .. } => cover.as_deref(),
        OverrideDraft::AsIs { .. } => None,
    }
}

pub fn is_http_url(value: &str) -> bool {
    match Url::parse(value.trim()) {
        Ok(url) => matches!(url.scheme(), "http" | "https"),
        Err(_) => false,
    }
}

pub async fn verify_cover_url(http: &reqwest::Client, url: &str) -> Option<OverrideSaveResult> {
    if !is_http_url(url) {
        return Some(OverrideSaveResult::NotAUrl {
            saved: false,
            reason: "cover-not-a-url",
        });
    }

    let check = async {
        let resp = http.get(url.trim()).send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Ok(Some(OverrideSaveResult::Unreachable {
                saved: false,
                reason: "cover-unreachable",
                status: Some(resp.status().as_u16()),
            }));
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        let is_image = content_type
            .as_deref()
            .map(|ct| ct.to_ascii_lowercase().starts_with("image/"))
            .unwrap_or(false);

        if !is_image {
            return Ok(Some(OverrideSaveResult::NotAnImage {
                saved: false,
                reason: "cover-not-an-image",
                content_type,
            }));
        }

        let mut stream = resp.bytes_stream();
        let mut has_bytes = false;
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| e.to_string())?;
            if !bytes.is_empty() {
                has_bytes = true;
                break;
            }
        }

        if !has_bytes {
            return Ok(Some(OverrideSaveResult::NotAnImage {
                saved: false,
                reason: "cover-not-an-image",
                content_type,
            }));
        }

        Ok::<Option<OverrideSaveResult>, String>(None)
    };

    match tokio::time::timeout(Duration::from_millis(COVER_TIMEOUT_MS), check).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) | Err(_) => {
            logger::warn("Override cover check failed");
            Some(OverrideSaveResult::Unreachable {
                saved: false,
                reason: "cover-unreachable",
                status: None,
            })
        }
    }
}

pub struct OverrideStore {
    path: PathBuf,
    entries: RwLock<HashMap<String, SavedOverride>>,
}

impl OverrideStore {
    pub fn new() -> Arc<Self> {
        let dir = logger::data_dir();
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("overrides.json");
        let entries = Self::load(&path);
        Arc::new(Self {
            path,
            entries: RwLock::new(entries),
        })
    }

    #[cfg(test)]
    pub fn in_memory() -> Arc<Self> {
        Arc::new(Self {
            path: PathBuf::new(),
            entries: RwLock::new(HashMap::new()),
        })
    }

    fn load(path: &PathBuf) -> HashMap<String, SavedOverride> {
        if path.as_os_str().is_empty() {
            return HashMap::new();
        }
        match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str::<OverridesSchema>(&raw)
                .map(|s| s.entries)
                .unwrap_or_default(),
            Err(_) => HashMap::new(),
        }
    }

    fn persist(&self, entries: &HashMap<String, SavedOverride>) {
        if self.path.as_os_str().is_empty() {
            return;
        }
        let schema = OverridesSchema {
            entries: entries.clone(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&schema) {
            let tmp = self.path.with_extension("json.tmp");
            if fs::write(&tmp, json.as_bytes()).is_ok() {
                let _ = fs::rename(&tmp, &self.path);
            } else {
                let _ = fs::write(&self.path, json.as_bytes());
            }
        }
    }

    pub fn accepts(&self, key: &str) -> bool {
        has_identity(key)
    }

    pub fn get(&self, key: &str) -> Option<SavedOverride> {
        if !has_identity(key) {
            return None;
        }
        self.entries.read().unwrap().get(key).cloned()
    }

    pub fn save(&self, key: &str, draft: OverrideDraft) -> Result<(), String> {
        if !has_identity(key) {
            return Err(format!("Refusing to save override under empty-identity key \"{key}\""));
        }
        let snapshot = {
            let mut guard = self.entries.write().unwrap();
            guard.insert(
                key.to_string(),
                SavedOverride {
                    draft,
                    saved_at: now_ms(),
                },
            );
            guard.clone()
        };
        self.persist(&snapshot);
        Ok(())
    }

    pub fn delete(&self, key: &str) {
        let maybe_snapshot = {
            let mut guard = self.entries.write().unwrap();
            if guard.remove(key).is_some() {
                Some(guard.clone())
            } else {
                None
            }
        };
        if let Some(snapshot) = maybe_snapshot {
            self.persist(&snapshot);
        }
    }

    pub fn list(&self) -> Vec<OverrideListEntry> {
        self.entries
            .read()
            .unwrap()
            .iter()
            .map(|(k, v)| OverrideListEntry {
                key: k.clone(),
                entry: v.clone(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_check_rejects_empty_titles() {
        assert!(!has_identity("video:"));
        assert!(!has_identity("video:   "));
        assert!(!has_identity("audio:|album"));
        assert!(!has_identity("bare"));
        assert!(has_identity("video:Frieren"));
        assert!(has_identity("tv:Frieren|2"));
        assert!(has_identity("audio:daft punk|discovery"));
        assert!(has_identity("file:C:\\Music\\track.mp3"));
    }

    #[test]
    fn store_round_trip_and_refusal() {
        let store = OverrideStore::in_memory();
        let draft = OverrideDraft::Video {
            title: Some("Frieren".into()),
            cover: None,
            media_kind: Some("tv".into()),
            source_filename: "frieren.mkv".into(),
        };
        assert!(store.save("video:", draft.clone()).is_err());
        assert!(store.save("tv:Frieren|1", draft).is_ok());
        assert!(store.get("tv:Frieren|1").is_some());
        assert_eq!(store.list().len(), 1);
        store.delete("tv:Frieren|1");
        assert!(store.get("tv:Frieren|1").is_none());
    }
}
