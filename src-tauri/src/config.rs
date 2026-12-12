use crate::logger;
use crate::models::{AppConfig, FileMetadata, VlcConfig};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tokio::sync::broadcast;

pub struct ConfigService {
    path: PathBuf,
    state: RwLock<AppConfig>,
    tx: broadcast::Sender<String>,
}

impl ConfigService {
    pub fn new() -> Arc<Self> {
        let dir = logger::data_dir();
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("vlc-rpc-config.json");
        let config = Self::load_from_disk(&path);
        let (tx, _) = broadcast::channel(64);
        logger::info(format!("Configuration loaded from {}", path.display()));
        Arc::new(Self {
            path,
            state: RwLock::new(config),
            tx,
        })
    }

    fn load_from_disk(path: &PathBuf) -> AppConfig {
        match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str::<AppConfig>(&raw).unwrap_or_else(|e| {
                logger::warn(format!("Failed to parse config, using defaults: {e}"));
                AppConfig::default()
            }),
            Err(_) => AppConfig::default(),
        }
    }

    fn persist(&self, cfg: &AppConfig) {
        if let Ok(json) = serde_json::to_string_pretty(cfg) {
            let tmp = self.path.with_extension("json.tmp");
            if fs::write(&tmp, json.as_bytes()).is_ok() {
                let _ = fs::rename(&tmp, &self.path);
            } else {
                let _ = fs::write(&self.path, json.as_bytes());
            }
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.tx.subscribe()
    }

    pub fn get_all(&self) -> AppConfig {
        self.state.read().unwrap().clone()
    }

    pub fn get_value(&self, key: Option<&str>) -> Value {
        let cfg = self.get_all();
        let root = serde_json::to_value(&cfg).unwrap_or(Value::Null);
        match key {
            Some(k) => root.get(k).cloned().unwrap_or(Value::Null),
            None => root,
        }
    }

    pub fn set_key(&self, key: &str, value: Value) -> bool {
        let mut cfg = self.state.write().unwrap();
        let mut root = match serde_json::to_value(&*cfg) {
            Ok(Value::Object(map)) => map,
            _ => return false,
        };

        if value.is_null() {
            root.remove(key);
        } else {
            root.insert(key.to_string(), value);
        }

        match serde_json::from_value::<AppConfig>(Value::Object(root)) {
            Ok(updated) => {
                *cfg = updated.clone();
                drop(cfg);
                self.persist(&updated);
                logger::info(format!("Config updated: {key}"));
                let _ = self.tx.send(key.to_string());
                true
            }
            Err(e) => {
                logger::error(format!("Rejected invalid config value for {key}: {e}"));
                false
            }
        }
    }

    pub fn update<F>(&self, key: &str, f: F)
    where
        F: FnOnce(&mut AppConfig),
    {
        let snapshot = {
            let mut cfg = self.state.write().unwrap();
            f(&mut cfg);
            cfg.clone()
        };
        self.persist(&snapshot);
        let _ = self.tx.send(key.to_string());
    }

    pub fn get_vlc(&self) -> VlcConfig {
        self.state.read().unwrap().vlc.clone()
    }

    pub fn set_vlc(&self, vlc: VlcConfig) {
        self.update("vlc", |c| c.vlc = vlc);
    }

    pub fn get_file_metadata(&self) -> HashMap<String, FileMetadata> {
        self.state.read().unwrap().file_metadata.clone()
    }

    pub fn set_file_metadata(&self, map: HashMap<String, FileMetadata>) {
        self.update("fileMetadata", |c| c.file_metadata = map);
    }
}
