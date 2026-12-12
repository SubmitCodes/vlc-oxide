use chrono::Local;
use once_cell::sync::OnceCell;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

struct FileLogger {
    path: PathBuf,
    backup_path: PathBuf,
    lock: Mutex<()>,
}

static LOGGER: OnceCell<FileLogger> = OnceCell::new();

pub fn data_dir() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("vlc-rpc")
}

pub fn init() {
    let logs_dir = data_dir().join("logs");
    let _ = fs::create_dir_all(&logs_dir);
    let _ = LOGGER.set(FileLogger {
        path: logs_dir.join("log.log"),
        backup_path: logs_dir.join("log.old.log"),
        lock: Mutex::new(()),
    });
}

pub fn log(level: &str, message: &str) {
    let ts = Local::now().format("%m-%d %H:%M:%S%.3f");
    let line = format!("[{ts}] [{level}] {message}\n");

    #[cfg(debug_assertions)]
    eprint!("{line}");

    if let Some(logger) = LOGGER.get() {
        if let Ok(_guard) = logger.lock.lock() {
            if let Ok(meta) = fs::metadata(&logger.path) {
                if meta.len() >= MAX_LOG_BYTES {
                    let _ = fs::remove_file(&logger.backup_path);
                    let _ = fs::rename(&logger.path, &logger.backup_path);
                }
            }
            if let Ok(mut file) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&logger.path)
            {
                let _ = file.write_all(line.as_bytes());
            }
        }
    }
}

pub fn info(msg: impl AsRef<str>) {
    log("info", msg.as_ref());
}

pub fn warn(msg: impl AsRef<str>) {
    log("warn", msg.as_ref());
}

pub fn error(msg: impl AsRef<str>) {
    log("error", msg.as_ref());
}
