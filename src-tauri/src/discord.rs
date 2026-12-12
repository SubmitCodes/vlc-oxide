use crate::config::ConfigService;
use crate::logger;
use crate::models::DiscordPresenceData;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use uuid::Uuid;

const DISCORD_CLIENT_ID: &str = "1345358480671772683";
const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

const INITIAL_BACKOFF_SECS: u64 = 5;
const MAX_BACKOFF_SECS: u64 = 60;
const IPC_IO_TIMEOUT: Duration = Duration::from_secs(4);

#[cfg(windows)]
type IpcStream = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(unix)]
type IpcStream = tokio::net::UnixStream;

struct ConnectionState {
    stream: Option<IpcStream>,
    app_name: Option<String>,
    reconnect_attempts: u32,
    next_retry_at: Option<Instant>,
}

pub struct DiscordClient {
    config: Arc<ConfigService>,
    connected: AtomicBool,
    conn: Mutex<ConnectionState>,
}

impl DiscordClient {
    pub fn new(config: Arc<ConfigService>) -> Arc<Self> {
        Arc::new(Self {
            config,
            connected: AtomicBool::new(false),
            conn: Mutex::new(ConnectionState {
                stream: None,
                app_name: None,
                reconnect_attempts: 0,
                next_retry_at: None,
            }),
        })
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub async fn application_name(&self) -> Option<String> {
        self.conn.lock().await.app_name.clone()
    }

    pub fn is_rpc_enabled(&self) -> bool {
        let cfg = self.config.get_all();
        if let Some(until) = cfg.rpc_disabled_until {
            let now = chrono::Utc::now().timestamp_millis();
            if now < until {
                return false;
            }
            self.config.update("rpcDisabledUntil", |c| {
                c.rpc_disabled_until = None;
            });
        }
        cfg.rpc_enabled
    }

    pub fn enable_rpc(&self) {
        self.config.update("rpcEnabled", |c| {
            c.rpc_enabled = true;
            c.rpc_disabled_until = None;
        });
        logger::info("RPC enabled");
    }

    pub fn disable_rpc(&self) {
        self.config.update("rpcEnabled", |c| {
            c.rpc_enabled = false;
            c.rpc_disabled_until = None;
        });
        logger::info("RPC disabled");
    }

    pub fn disable_rpc_temporary(&self, minutes: i64) {
        let until = chrono::Utc::now().timestamp_millis() + minutes * 60 * 1000;
        self.config.update("rpcDisabledUntil", |c| {
            c.rpc_enabled = true;
            c.rpc_disabled_until = Some(until);
        });
        logger::info(format!("RPC temporarily disabled for {minutes} minutes"));
    }

    pub async fn connect(&self) -> bool {
        let mut guard = self.conn.lock().await;
        if guard.stream.is_some() && self.is_connected() {
            return true;
        }
        self.open_connection_locked(&mut guard).await
    }

    pub async fn force_reconnect(&self) -> bool {
        let mut guard = self.conn.lock().await;
        guard.stream = None;
        guard.next_retry_at = None;
        self.connected.store(false, Ordering::Relaxed);
        self.open_connection_locked(&mut guard).await
    }

    async fn open_connection_locked(&self, state: &mut ConnectionState) -> bool {
        state.stream = None;
        state.app_name = None;
        self.connected.store(false, Ordering::Relaxed);

        let Some(mut stream) = open_discord_pipe().await else {
            self.schedule_backoff_locked(state);
            return false;
        };

        let handshake = json!({ "v": 1, "client_id": DISCORD_CLIENT_ID });
        if write_packet(&mut stream, OP_HANDSHAKE, &handshake)
            .await
            .is_err()
        {
            self.schedule_backoff_locked(state);
            return false;
        }

        match read_frame_response(&mut stream).await {
            Ok((OP_FRAME, payload)) if payload.get("evt").and_then(|v| v.as_str()) == Some("READY") => {
                state.stream = Some(stream);
                state.reconnect_attempts = 0;
                state.next_retry_at = None;
                self.connected.store(true, Ordering::Relaxed);
                logger::info("Connected to Discord RPC");
                true
            }
            Ok((op, _)) => {
                logger::warn(format!("Unexpected Discord handshake opcode: {op}"));
                self.schedule_backoff_locked(state);
                false
            }
            Err(err) => {
                logger::warn(format!("Discord handshake failed: {err}"));
                self.schedule_backoff_locked(state);
                false
            }
        }
    }

    fn schedule_backoff_locked(&self, state: &mut ConnectionState) {
        let exp = 1u64.checked_shl(state.reconnect_attempts.min(6)).unwrap_or(64);
        let delay = (INITIAL_BACKOFF_SECS.saturating_mul(exp)).min(MAX_BACKOFF_SECS);
        state.reconnect_attempts = state.reconnect_attempts.saturating_add(1);
        state.next_retry_at = Some(Instant::now() + Duration::from_secs(delay));
        if state.reconnect_attempts <= 3 || state.reconnect_attempts % 10 == 0 {
            logger::info(format!(
                "Discord not reachable; retrying in {delay}s (attempt {})",
                state.reconnect_attempts
            ));
        }
    }

    pub async fn update(&self, presence: &DiscordPresenceData) -> bool {
        if !self.is_rpc_enabled() {
            return false;
        }

        let mut guard = self.conn.lock().await;
        if guard.stream.is_none() {
            if let Some(next_at) = guard.next_retry_at {
                if Instant::now() < next_at {
                    return false;
                }
            }
            if !self.open_connection_locked(&mut guard).await {
                return false;
            }
        }

        let default_large = self.config.get_all().large_image;
        let activity = build_activity_json(presence, &default_large);
        let nonce = Uuid::new_v4().to_string();
        let frame = json!({
            "cmd": "SET_ACTIVITY",
            "args": {
                "pid": std::process::id(),
                "activity": activity,
            },
            "nonce": nonce,
        });

        let stream = match guard.stream.as_mut() {
            Some(s) => s,
            None => return false,
        };

        if let Err(err) = write_packet(stream, OP_FRAME, &frame).await {
            logger::warn(format!("Discord IPC write failed: {err}"));
            guard.stream = None;
            self.connected.store(false, Ordering::Relaxed);
            self.schedule_backoff_locked(&mut guard);
            return false;
        }

        match read_frame_response(stream).await {
            Ok((OP_FRAME, payload)) => {
                if payload.get("evt").and_then(|v| v.as_str()) == Some("ERROR") {
                    // Rejected activity does NOT kill an otherwise healthy IPC pipe!
                    logger::warn(format!("Discord rejected activity: {payload}"));
                    return false;
                }
                if presence.name.is_none() {
                    let name = payload
                        .get("data")
                        .and_then(|d| d.get("name"))
                        .and_then(|n| n.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    guard.app_name = name;
                }
                true
            }
            Ok((OP_CLOSE, _)) => {
                logger::info("Discord closed IPC connection");
                guard.stream = None;
                self.connected.store(false, Ordering::Relaxed);
                self.schedule_backoff_locked(&mut guard);
                false
            }
            Ok(_) => true,
            Err(err) => {
                logger::warn(format!("Discord IPC read failed: {err}"));
                guard.stream = None;
                self.connected.store(false, Ordering::Relaxed);
                self.schedule_backoff_locked(&mut guard);
                false
            }
        }
    }

    pub async fn clear(&self) -> bool {
        let mut guard = self.conn.lock().await;
        if guard.stream.is_none() {
            return false;
        }

        let frame = json!({
            "cmd": "SET_ACTIVITY",
            "args": {
                "pid": std::process::id(),
                "activity": Value::Null,
            },
            "nonce": Uuid::new_v4().to_string(),
        });

        let stream = match guard.stream.as_mut() {
            Some(s) => s,
            None => return false,
        };

        if let Err(err) = write_packet(stream, OP_FRAME, &frame).await {
            logger::warn(format!("Discord IPC clear failed: {err}"));
            guard.stream = None;
            self.connected.store(false, Ordering::Relaxed);
            self.schedule_backoff_locked(&mut guard);
            return false;
        }

        match read_frame_response(stream).await {
            Ok((OP_FRAME, _)) => true,
            Ok((OP_CLOSE, _)) | Err(_) => {
                guard.stream = None;
                self.connected.store(false, Ordering::Relaxed);
                self.schedule_backoff_locked(&mut guard);
                false
            }
            Ok(_) => true,
        }
    }

    pub async fn close(&self) {
        let mut guard = self.conn.lock().await;
        guard.reconnect_attempts = 0;
        guard.next_retry_at = None;
        guard.app_name = None;
        self.connected.store(false, Ordering::Relaxed);
        if let Some(mut stream) = guard.stream.take() {
            let clear = json!({
                "cmd": "SET_ACTIVITY",
                "args": { "pid": std::process::id(), "activity": Value::Null },
                "nonce": Uuid::new_v4().to_string(),
            });
            let _ = write_packet(&mut stream, OP_FRAME, &clear).await;
            let _ = write_packet(&mut stream, OP_CLOSE, &json!({})).await;
            logger::info("Closed Discord connection");
        }
    }
}

fn build_activity_json(presence: &DiscordPresenceData, default_large_image: &str) -> Value {
    let mut act = serde_json::Map::new();
    act.insert(
        "type".into(),
        json!(presence.activity_type.unwrap_or(0)),
    );
    // StatusDisplayType.DETAILS = 2 (shows details as the status line)
    act.insert("status_display_type".into(), json!(2));
    act.insert(
        "instance".into(),
        json!(presence.instance.unwrap_or(false)),
    );

    if let Some(name) = &presence.name {
        if !name.is_empty() {
            act.insert("name".into(), json!(name));
        }
    }
    if let Some(details) = &presence.details {
        if !details.is_empty() {
            act.insert("details".into(), json!(details));
        }
    }
    if let Some(state) = &presence.state {
        if !state.is_empty() {
            act.insert("state".into(), json!(state));
        }
    }

    let mut timestamps = serde_json::Map::new();
    if let Some(start) = presence.start_timestamp {
        timestamps.insert("start".into(), json!(start * 1000));
    }
    if let Some(end) = presence.end_timestamp {
        timestamps.insert("end".into(), json!(end * 1000));
    }
    if !timestamps.is_empty() {
        act.insert("timestamps".into(), Value::Object(timestamps));
    }

    let mut assets = serde_json::Map::new();
    let large_key = presence
        .large_image
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(default_large_image);
    if !large_key.is_empty() {
        assets.insert("large_image".into(), json!(large_key));
    }
    if let Some(large_text) = &presence.large_text {
        if !large_text.is_empty() {
            assets.insert("large_text".into(), json!(large_text));
        }
    }
    if let Some(small_image) = &presence.small_image {
        if !small_image.is_empty() {
            assets.insert("small_image".into(), json!(small_image));
        }
    }
    if let Some(small_text) = &presence.small_text {
        if !small_text.is_empty() {
            assets.insert("small_text".into(), json!(small_text));
        }
    }
    if !assets.is_empty() {
        act.insert("assets".into(), Value::Object(assets));
    }

    if let Some(buttons) = &presence.buttons {
        if !buttons.is_empty() {
            act.insert("buttons".into(), json!(buttons));
        }
    }

    Value::Object(act)
}

#[cfg(windows)]
async fn open_discord_pipe() -> Option<IpcStream> {
    use tokio::net::windows::named_pipe::ClientOptions;

    for i in 0..10 {
        let pipe = format!(r"\\.\pipe\discord-ipc-{i}");
        if let Ok(client) = ClientOptions::new().open(&pipe) {
            return Some(client);
        }
    }
    None
}

#[cfg(unix)]
async fn open_discord_pipe() -> Option<IpcStream> {
    let dirs = [
        std::env::var("XDG_RUNTIME_DIR").ok(),
        std::env::var("TMPDIR").ok(),
        std::env::var("TMP").ok(),
        std::env::var("TEMP").ok(),
        Some("/tmp".to_string()),
    ];
    for dir in dirs.into_iter().flatten() {
        for i in 0..10 {
            let path = format!("{dir}/discord-ipc-{i}");
            if let Ok(stream) = tokio::net::UnixStream::connect(&path).await {
                return Some(stream);
            }
        }
    }
    None
}

async fn write_packet(stream: &mut IpcStream, opcode: u32, payload: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(payload)?;
    let mut buf = Vec::with_capacity(8 + body.len());
    buf.extend_from_slice(&opcode.to_le_bytes());
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(&body);

    tokio::time::timeout(IPC_IO_TIMEOUT, stream.write_all(&buf))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "IPC write timeout"))??;
    Ok(())
}

async fn read_packet(stream: &mut IpcStream) -> std::io::Result<(u32, Value)> {
    let mut header = [0u8; 8];
    tokio::time::timeout(IPC_IO_TIMEOUT, stream.read_exact(&mut header))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "IPC read timeout"))??;

    let opcode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if length > 4 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "IPC frame too large",
        ));
    }

    let mut body = vec![0u8; length];
    tokio::time::timeout(IPC_IO_TIMEOUT, stream.read_exact(&mut body))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "IPC body timeout"))??;

    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    Ok((opcode, parsed))
}

async fn read_frame_response(stream: &mut IpcStream) -> std::io::Result<(u32, Value)> {
    loop {
        let (op, val) = read_packet(stream).await?;
        if op == OP_PING {
            let _ = write_packet(stream, OP_PONG, &val).await;
            continue;
        }
        return Ok((op, val));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_activity_json_with_ms_timestamps_and_display_type() {
        let data = DiscordPresenceData {
            details: Some("Probablemente".into()),
            state: Some("by Christian Nodal".into()),
            start_timestamp: Some(1_700_000_000),
            end_timestamp: Some(1_700_000_200),
            large_image: Some("https://example.com/cover.jpg".into()),
            large_text: Some("Me Dejé Llevar".into()),
            small_image: Some("playing".into()),
            small_text: Some("Playing".into()),
            activity_type: Some(2),
            ..Default::default()
        };
        let v = build_activity_json(&data, "logo");
        assert_eq!(v["type"], 2);
        assert_eq!(v["status_display_type"], 2);
        assert_eq!(v["timestamps"]["start"], 1_700_000_000_000i64);
        assert_eq!(v["timestamps"]["end"], 1_700_000_200_000i64);
        assert_eq!(v["assets"]["large_image"], "https://example.com/cover.jpg");
    }
}
