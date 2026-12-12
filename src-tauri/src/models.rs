use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ─── Layout ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum LayoutPiece {
    Value { name: String },
    Text { text: String },
}

pub type LayoutLine = Vec<LayoutPiece>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MusicLayout {
    #[serde(default)]
    pub activity_name: LayoutLine,
    #[serde(default)]
    pub details: LayoutLine,
    #[serde(default)]
    pub state: LayoutLine,
    #[serde(default)]
    pub large_text: LayoutLine,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoLayout {
    #[serde(default)]
    pub details: LayoutLine,
    #[serde(default)]
    pub state: LayoutLine,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum MusicLayoutChoice {
    Default,
    Custom { layout: MusicLayout },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum VideoLayoutChoice {
    Default,
    Custom { layout: VideoLayout },
}

// ─── Config ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VlcConfig {
    #[serde(default = "default_http_port")]
    pub http_port: u16,
    #[serde(default)]
    pub http_password: String,
    #[serde(default)]
    pub http_enabled: bool,
}

fn default_http_port() -> u16 {
    9080
}

impl Default for VlcConfig {
    fn default() -> Self {
        Self {
            http_port: 9080,
            http_password: String::new(),
            http_enabled: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FileMetadata {
    #[serde(rename = "X-COVER-URL", default)]
    pub cover_url: String,
    #[serde(rename = "X-APP-VERSION", default)]
    pub app_version: String,
    #[serde(rename = "X-PROCESSED-BY", default)]
    pub processed_by: String,
    #[serde(rename = "X-EXPIRY-DATE", default)]
    pub expiry_date: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    #[serde(default = "default_large_image")]
    pub large_image: String,
    #[serde(default = "default_paused_image")]
    pub paused_image: String,
    #[serde(default = "default_playing_image")]
    pub playing_image: String,
    #[serde(default = "default_presence_interval")]
    pub presence_update_interval: u64,
    #[serde(default = "default_status_timeout")]
    pub status_timeout: u64,
    #[serde(default)]
    pub vlc: VlcConfig,
    #[serde(default = "default_true")]
    pub is_first_run: bool,
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default = "default_true")]
    pub start_with_system: bool,
    #[serde(default)]
    pub file_metadata: HashMap<String, FileMetadata>,
    #[serde(default = "default_true")]
    pub rpc_enabled: bool,
    #[serde(default)]
    pub hide_when_paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpc_disabled_until: Option<i64>,
    #[serde(default = "default_music_choice", skip_serializing_if = "Option::is_none")]
    pub layout_preset: Option<MusicLayoutChoice>,
    #[serde(default = "default_video_choice", skip_serializing_if = "Option::is_none")]
    pub video_layout_preset: Option<VideoLayoutChoice>,
}

fn default_large_image() -> String {
    "logo".into()
}
fn default_paused_image() -> String {
    "paused".into()
}
fn default_playing_image() -> String {
    "playing".into()
}
fn default_presence_interval() -> u64 {
    1500
}
fn default_status_timeout() -> u64 {
    2000
}
fn default_true() -> bool {
    true
}
fn default_music_choice() -> Option<MusicLayoutChoice> {
    Some(MusicLayoutChoice::Default)
}
fn default_video_choice() -> Option<VideoLayoutChoice> {
    Some(VideoLayoutChoice::Default)
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            large_image: default_large_image(),
            paused_image: default_paused_image(),
            playing_image: default_playing_image(),
            presence_update_interval: default_presence_interval(),
            status_timeout: default_status_timeout(),
            vlc: VlcConfig::default(),
            is_first_run: true,
            minimize_to_tray: true,
            start_with_system: true,
            file_metadata: HashMap::new(),
            rpc_enabled: true,
            hide_when_paused: false,
            rpc_disabled_until: None,
            layout_preset: Some(MusicLayoutChoice::Default),
            video_layout_preset: Some(VideoLayoutChoice::Default),
        }
    }
}

// ─── VLC Status ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VlcPlayback {
    pub position: f64,
    pub time: i64,
    pub duration: i64,
    pub rate: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VlcMedia {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artwork_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VlcStatus {
    pub active: bool,
    pub status: String,
    pub timestamp: i64,
    pub plid: Option<i64>,
    pub playback: VlcPlayback,
    pub media_type: String,
    pub media: VlcMedia,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_info: Option<VideoInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VlcConnectionStatus {
    pub is_running: bool,
    pub reason: String,
}

// ─── Media Info ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContentMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clean_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub movie_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anime_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DetectedMediaInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_metadata: Option<ContentMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_image_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_image_source_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub override_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub override_active: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_name_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub override_binding: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaInfoResponse {
    #[serde(flatten)]
    pub status: VlcStatus,
    #[serde(flatten)]
    pub detected: DetectedMediaInfo,
}

// ─── Presence ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresenceButton {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiscordPresenceData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_timestamp: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_timestamp: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub large_image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub large_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub small_image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub small_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub party_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub party_size: Option<[u32; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buttons: Option<Vec<PresenceButton>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity_type: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum LastSentPresence {
    Unknown,
    Cleared {
        reason: String,
    },
    #[serde(rename_all = "camelCase")]
    Sent {
        presence: DiscordPresenceData,
        sent_at: i64,
        application_name: Option<String>,
    },
}

// ─── Overrides ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum OverrideDraft {
    #[serde(rename = "video", rename_all = "camelCase")]
    Video {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cover: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_kind: Option<String>,
        source_filename: String,
    },
    #[serde(rename = "audio", rename_all = "camelCase")]
    Audio {
        cover: String,
        source_filename: String,
    },
    #[serde(rename = "untagged-audio", rename_all = "camelCase")]
    UntaggedAudio {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artist: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cover: Option<String>,
        source_filename: String,
    },
    #[serde(rename = "as-is", rename_all = "camelCase")]
    AsIs {
        source_filename: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedOverride {
    #[serde(flatten)]
    pub draft: OverrideDraft,
    pub saved_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverrideListEntry {
    pub key: String,
    #[serde(rename = "override")]
    pub entry: SavedOverride,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum OverrideSaveResult {
    Saved {
        saved: bool,
    },
    NotAUrl {
        saved: bool,
        reason: &'static str,
    },
    Unreachable {
        saved: bool,
        reason: &'static str,
        status: Option<u16>,
    },
    NotAnImage {
        saved: bool,
        reason: &'static str,
        #[serde(rename = "contentType")]
        content_type: Option<String>,
    },
    StoreRefused {
        saved: bool,
        reason: &'static str,
    },
}

#[derive(Debug, Clone)]
pub struct OverrideTarget {
    pub kind: String,
    pub key: String,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct CorrectedTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub source: String,
}

// ─── Updates & Metadata ────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum UpdateAvailability {
    None,
    Available { version: String },
    Downloading { version: String, percent: u8 },
    Ready { version: String },
    Failed { version: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum UpdateCheckResult {
    #[serde(rename = "found")]
    Found { version: String },
    #[serde(rename = "up-to-date")]
    UpToDate,
    #[serde(rename = "busy")]
    Busy,
    #[serde(rename = "failed")]
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatusResponse {
    pub is_portable: bool,
    pub update_check_in_progress: bool,
    pub retry_count: u32,
    pub current_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearCacheResponse {
    pub success: bool,
    pub message: String,
    pub files_removed: usize,
}
