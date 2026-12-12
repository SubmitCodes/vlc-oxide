use crate::cover::{CoverOutcome, CoverResolver};
use crate::logger;
use crate::models::{CorrectedTags, OverrideDraft, OverrideTarget, VlcMedia, VlcStatus};
use crate::overrides::OverrideStore;
use crate::similarity::{dice_similarity, normalize};
use crate::vlc::VlcClient;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, Mutex as AsyncMutex};
use url::Url;

const TRACK_PREFIX: &str = "track:";
const AUDIO_OVERRIDE_PREFIX: &str = "audio:";
const FILE_OVERRIDE_PREFIX: &str = "file:";
const FINGERPRINT_PREFIX: &str = "fp:";

const IDENTITY_GATE_THRESHOLD: f64 = 0.92;
const CREDIT_WEIGHT: f64 = 0.5;
const TITLE_WEIGHT: f64 = 0.3;
const ALBUM_WEIGHT: f64 = 0.2;
const SHARED_CREDIT_SCORE: f64 = 0.4;
const NEUTRAL_ALBUM_SCORE: f64 = 0.5;
const SCORE_THRESHOLD: f64 = 0.55;

const MIN_IDENTITY_SCORE: f64 = 0.9;
const MIN_IDENTITY_MARGIN: f64 = 0.05;
const MIN_NAMING_SCORE: f64 = 0.93;

const ITUNES_ENDPOINT: &str = "https://itunes.apple.com/search";
const ITUNES_MIN_INTERVAL_MS: u64 = 3_000;
const MB_ENDPOINT: &str = "https://musicbrainz.org/ws/2/recording";
const MB_MIN_INTERVAL_MS: u64 = 1_000;
const CAA_BASE_URL: &str = "https://coverartarchive.org";
const ACOUSTID_ENDPOINT: &str = "https://api.acoustid.org/v2/lookup";
const ACOUSTID_MIN_INTERVAL_MS: u64 = 1_000;
const ACOUSTID_COOLDOWN_MS: i64 = 60_000;
const REQUEST_TIMEOUT_MS: u64 = 5_000;
const ACOUSTID_TIMEOUT_MS: u64 = 8_000;
const FPCALC_TIMEOUT_MS: u64 = 10_000;

const CACHE_VERSION: u32 = 1;
const MAX_RESOLVED: usize = 300;
const MAX_UNRESOLVED: usize = 500;
const TTL_PROVIDER_ERROR_MS: i64 = 5_000;
const TTL_STABLE_MISS_MS: i64 = 24 * 60 * 60 * 1000;

static RE_BRACKETED_COLLAB: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\s*[\(\[]\s*(?:featuring|feat|ft|con|with)\b\.?\s+([^\)\]]+?)\s*[\)\]]\s*$")
        .unwrap()
});
static RE_TRAILING_COLLAB: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\s+(?:featuring|feat|ft)\b\.?\s+([^\)\]]+?)\s*$").unwrap()
});
static RE_AUDIO_EXT: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\.(?:mp3|m4a|m4b|aac|flac|alac|ogg|oga|opus|wav|wma|aiff?|ape|mpc|mka|dsf|dff)$")
        .unwrap()
});

// ─── Data Types ────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct TrackQuery {
    pub artists: Vec<String>,
    pub title: String,
    pub album: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IdentifiedName {
    pub title: String,
    pub artist: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MusicResult {
    pub cover: String,
    pub provider: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<IdentifiedName>,
}

#[derive(Debug, Clone)]
pub struct CandidateRelease {
    pub id: Option<String>,
    pub title: String,
    pub date: Option<String>,
    pub release_group_id: Option<String>,
    pub cover_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RecordingCandidate {
    pub provider: String,
    pub id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub releases: Vec<CandidateRelease>,
    pub rank: usize,
}

#[derive(Debug, Clone)]
pub struct FingerprintMatch {
    pub score: f64,
    pub id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub releases: Vec<CandidateRelease>,
    pub rank: usize,
}

#[derive(Debug, Clone)]
pub struct AudioFileIdentity {
    pub path: String,
    pub size: u64,
    pub modified_at: i64,
}

#[derive(Debug, Clone)]
enum StepOutcome {
    Resolved(MusicResult),
    Unresolved(String),
}

// ─── Keys & Credits ────────────────────────────────────────────────────────

pub fn split_collaboration(title: &str) -> (String, Vec<String>) {
    if let Some(caps) = RE_BRACKETED_COLLAB.captures(title) {
        if let (Some(full), Some(collab)) = (caps.get(0), caps.get(1)) {
            return (
                title[..full.start()].trim().to_string(),
                vec![collab.as_str().trim().to_string()],
            );
        }
    }
    if let Some(caps) = RE_TRAILING_COLLAB.captures(title) {
        if let (Some(full), Some(collab)) = (caps.get(0), caps.get(1)) {
            return (
                title[..full.start()].trim().to_string(),
                vec![collab.as_str().trim().to_string()],
            );
        }
    }
    (title.to_string(), Vec::new())
}

pub fn music_key(query: &TrackQuery) -> String {
    let mut artists: Vec<String> = query
        .artists
        .iter()
        .map(|a| normalize(a))
        .filter(|a| !a.is_empty())
        .collect();
    artists.sort();
    format!(
        "{TRACK_PREFIX}{}|{}|{}",
        artists.join("|"),
        normalize(&query.title),
        normalize(query.album.as_deref().unwrap_or(""))
    )
}

pub fn audio_override_key(query: &TrackQuery) -> String {
    let artist = normalize(query.artists.first().map(|s| s.as_str()).unwrap_or(""));
    let album = normalize(query.album.as_deref().unwrap_or(""));
    let record = if !album.is_empty() {
        album
    } else {
        normalize(&query.title)
    };
    format!("{AUDIO_OVERRIDE_PREFIX}{artist}|{record}")
}

pub fn file_override_key(path: &str) -> String {
    format!("{FILE_OVERRIDE_PREFIX}{path}")
}

pub fn fingerprint_key(file: &AudioFileIdentity) -> String {
    let identity = format!("{}|{}|{}", file.path, file.size, file.modified_at);
    let mut hasher = Sha1::new();
    hasher.update(identity.as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("{FINGERPRINT_PREFIX}{hex}")
}

pub fn override_covers_track(cache_key: &str, override_key: &str) -> bool {
    if !cache_key.starts_with(TRACK_PREFIX) || !override_key.starts_with(AUDIO_OVERRIDE_PREFIX) {
        return false;
    }
    let rest_ov = &override_key[AUDIO_OVERRIDE_PREFIX.len()..];
    let Some(sep) = rest_ov.find('|') else {
        return false;
    };
    let artist = &rest_ov[..sep];
    let record = &rest_ov[sep + 1..];

    let parts: Vec<&str> = cache_key[TRACK_PREFIX.len()..].split('|').collect();
    if parts.len() < 2 {
        return false;
    }
    let album = parts[parts.len() - 1];
    let title = parts[parts.len() - 2];
    let artists = &parts[..parts.len() - 2];

    if !artists.contains(&artist) {
        return false;
    }
    if !album.is_empty() {
        album == record
    } else {
        title == record
    }
}

// ─── Scorers ───────────────────────────────────────────────────────────────

fn matches_norm(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || dice_similarity(a, b) >= IDENTITY_GATE_THRESHOLD
}

pub fn album_matches(album: &str, release_title: &str) -> bool {
    let wanted = normalize(album);
    if wanted.is_empty() {
        return false;
    }
    matches_norm(&wanted, &normalize(release_title))
}

fn normalized_names(names: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for name in names {
        let n = normalize(name);
        if !n.is_empty() && seen.insert(n.clone()) {
            out.push(n);
        }
    }
    out
}

fn credited_as_whole(wanted: &[String], credited: &[String]) -> bool {
    matches_norm(&wanted.join(" "), &credited.join(" "))
}

fn is_credited(wanted: &[String], credited: &[String]) -> bool {
    if credited_as_whole(wanted, credited) {
        return true;
    }
    wanted
        .iter()
        .any(|w| credited.iter().any(|c| matches_norm(w, c)))
}

fn credit_score(wanted: &[String], credited: &[String]) -> f64 {
    let same = credited_as_whole(wanted, credited)
        || (wanted.len() == credited.len()
            && wanted
                .iter()
                .all(|w| credited.iter().any(|c| matches_norm(w, c))));
    if same {
        1.0
    } else {
        SHARED_CREDIT_SCORE
    }
}

pub fn pick_best_recording<'a>(
    query: &TrackQuery,
    candidates: &'a [RecordingCandidate],
) -> Option<&'a RecordingCandidate> {
    let wanted_artists = normalized_names(&query.artists);
    let wanted_title = normalize(&query.title);

    let mut best: Option<&RecordingCandidate> = None;
    let mut best_score = -1.0_f64;

    for cand in candidates {
        let credited_artists = normalized_names(&cand.artists);
        if !is_credited(&wanted_artists, &credited_artists) {
            continue;
        }
        let cand_title = normalize(&cand.title);
        if !matches_norm(&wanted_title, &cand_title) {
            continue;
        }

        let alb_score = if cand
            .releases
            .iter()
            .any(|r| album_matches(query.album.as_deref().unwrap_or(""), &r.title))
        {
            1.0
        } else {
            NEUTRAL_ALBUM_SCORE
        };

        let score = credit_score(&wanted_artists, &credited_artists) * CREDIT_WEIGHT
            + dice_similarity(&wanted_title, &cand_title) * TITLE_WEIGHT
            + alb_score * ALBUM_WEIGHT;

        let wins = match best {
            None => true,
            Some(prev) => {
                score > best_score
                    || ((score - best_score).abs() < f64::EPSILON && cand.rank < prev.rank)
            }
        };
        if wins {
            best_score = score;
            best = Some(cand);
        }
    }

    if best_score >= SCORE_THRESHOLD {
        best
    } else {
        None
    }
}

enum Identification {
    Unidentified,
    CoverOnly(FingerprintMatch),
    Named(FingerprintMatch),
}

fn pick_identified(matches: Vec<FingerprintMatch>) -> Identification {
    let mut confident: Vec<FingerprintMatch> = matches
        .into_iter()
        .filter(|m| m.score >= MIN_IDENTITY_SCORE && !m.id.is_empty())
        .collect();
    confident.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.rank.cmp(&b.rank))
    });

    let Some(best) = confident.first().cloned() else {
        return Identification::Unidentified;
    };

    if let Some(runner_up) = confident.get(1) {
        if best.score - runner_up.score < MIN_IDENTITY_MARGIN {
            let same = normalize(&best.artists.join(" ")) == normalize(&runner_up.artists.join(" "));
            return if same {
                Identification::CoverOnly(best)
            } else {
                Identification::Unidentified
            };
        }
    }

    if best.score >= MIN_NAMING_SCORE {
        Identification::Named(best)
    } else {
        Identification::CoverOnly(best)
    }
}

// ─── External Providers ────────────────────────────────────────────────────

struct ITunesProvider {
    http: reqwest::Client,
    last_req: AsyncMutex<Option<Instant>>,
}

#[derive(Deserialize)]
struct ITunesResp {
    #[serde(rename = "resultCount", default)]
    result_count: usize,
    #[serde(default)]
    results: Vec<ITunesTrack>,
}

#[derive(Deserialize)]
struct ITunesTrack {
    #[serde(rename = "trackId", default)]
    track_id: i64,
    #[serde(rename = "trackName", default)]
    track_name: String,
    #[serde(rename = "artistName", default)]
    artist_name: String,
    #[serde(rename = "collectionName")]
    collection_name: Option<String>,
    #[serde(rename = "releaseDate")]
    release_date: Option<String>,
    #[serde(rename = "artworkUrl100")]
    artwork_url_100: Option<String>,
}

impl ITunesProvider {
    fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            last_req: AsyncMutex::new(None),
        }
    }

    async fn search(&self, query: &TrackQuery) -> Result<Vec<RecordingCandidate>, String> {
        {
            let mut last = self.last_req.lock().await;
            if let Some(prev) = *last {
                let min = Duration::from_millis(ITUNES_MIN_INTERVAL_MS);
                if prev.elapsed() < min {
                    tokio::time::sleep(min - prev.elapsed()).await;
                }
            }
            *last = Some(Instant::now());
        }

        let mut terms = query.artists.clone();
        terms.push(query.title.clone());
        let term = terms.join(" ");

        let resp = tokio::time::timeout(
            Duration::from_millis(REQUEST_TIMEOUT_MS),
            self.http
                .get(ITUNES_ENDPOINT)
                .query(&[("term", term.as_str()), ("entity", "song"), ("limit", "5")])
                .send(),
        )
        .await
        .map_err(|_| "iTunes timeout".to_string())?
        .map_err(|e| e.to_string())?;

        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status().as_u16()));
        }

        let body: ITunesResp = resp.json().await.map_err(|e| e.to_string())?;
        if body.result_count == 0 {
            return Ok(Vec::new());
        }

        Ok(body
            .results
            .into_iter()
            .enumerate()
            .map(|(idx, track)| {
                let (title, collaborators) = split_collaboration(&track.track_name);
                let cover_url = track.artwork_url_100.map(|u| {
                    if let Some(prefix) = u.strip_suffix("100x100bb.jpg") {
                        format!("{prefix}600x600bb.jpg")
                    } else {
                        u
                    }
                });
                let mut artists = vec![track.artist_name];
                artists.extend(collaborators);
                RecordingCandidate {
                    provider: "itunes".into(),
                    id: track.track_id.to_string(),
                    title: title.clone(),
                    artists,
                    releases: vec![CandidateRelease {
                        id: None,
                        title: track.collection_name.unwrap_or(title),
                        date: track.release_date,
                        release_group_id: None,
                        cover_url,
                    }],
                    rank: idx,
                }
            })
            .collect())
    }
}

struct MusicBrainzProvider {
    http: reqwest::Client,
    last_req: AsyncMutex<Option<Instant>>,
}

#[derive(Deserialize)]
struct MbResp {
    error: Option<String>,
    #[serde(default)]
    recordings: Vec<MbRecording>,
}

#[derive(Deserialize)]
struct MbRecording {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(rename = "artist-credit", default)]
    artist_credit: Vec<MbArtistCredit>,
    #[serde(default)]
    releases: Vec<MbRelease>,
}

#[derive(Deserialize)]
struct MbArtistCredit {
    name: Option<String>,
    artist: Option<MbArtistInner>,
}

#[derive(Deserialize)]
struct MbArtistInner {
    name: Option<String>,
}

#[derive(Deserialize)]
struct MbRelease {
    id: Option<String>,
    #[serde(default)]
    title: String,
    date: Option<String>,
    #[serde(rename = "release-group")]
    release_group: Option<MbReleaseGroup>,
}

#[derive(Deserialize)]
struct MbReleaseGroup {
    id: Option<String>,
}

fn escape_lucene(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

impl MusicBrainzProvider {
    fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            last_req: AsyncMutex::new(None),
        }
    }

    async fn search(&self, query: &TrackQuery) -> Result<Vec<RecordingCandidate>, String> {
        {
            let mut last = self.last_req.lock().await;
            if let Some(prev) = *last {
                let min = Duration::from_millis(MB_MIN_INTERVAL_MS);
                if prev.elapsed() < min {
                    tokio::time::sleep(min - prev.elapsed()).await;
                }
            }
            *last = Some(Instant::now());
        }

        let artist = query
            .artists
            .iter()
            .find(|a| !a.trim().is_empty())
            .map(|s| s.as_str());
        let lucene = match artist {
            Some(a) => format!(
                "artist:\"{}\" AND recording:\"{}\"",
                escape_lucene(a),
                escape_lucene(&query.title)
            ),
            None => format!("recording:\"{}\"", escape_lucene(&query.title)),
        };

        let ua = format!(
            "vlc-oxide/{} ( https://github.com/SubmitCodes/vlc-oxide )",
            env!("CARGO_PKG_VERSION")
        );

        let resp = tokio::time::timeout(
            Duration::from_millis(REQUEST_TIMEOUT_MS),
            self.http
                .get(MB_ENDPOINT)
                .header("User-Agent", ua)
                .query(&[("query", lucene.as_str()), ("fmt", "json"), ("limit", "5")])
                .send(),
        )
        .await
        .map_err(|_| "MusicBrainz timeout".to_string())?
        .map_err(|e| e.to_string())?;

        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status().as_u16()));
        }

        let body: MbResp = resp.json().await.map_err(|e| e.to_string())?;
        if body.error.is_some() {
            return Err("MusicBrainz returned error payload".into());
        }

        Ok(body
            .recordings
            .into_iter()
            .enumerate()
            .map(|(idx, rec)| {
                let artists = rec
                    .artist_credit
                    .into_iter()
                    .filter_map(|c| c.name.or_else(|| c.artist.and_then(|a| a.name)))
                    .filter(|s| !s.is_empty())
                    .collect();
                let releases = rec
                    .releases
                    .into_iter()
                    .map(|r| CandidateRelease {
                        id: r.id,
                        title: r.title,
                        date: r.date,
                        release_group_id: r.release_group.and_then(|rg| rg.id),
                        cover_url: None,
                    })
                    .collect();
                RecordingCandidate {
                    provider: "musicbrainz".into(),
                    id: rec.id,
                    title: rec.title,
                    artists,
                    releases,
                    rank: idx,
                }
            })
            .collect())
    }
}

struct CoverArtArchive {
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct CaaResp {
    #[serde(default)]
    images: Vec<CaaImage>,
}

#[derive(Deserialize)]
struct CaaImage {
    #[serde(default)]
    front: bool,
    #[serde(default)]
    image: String,
    #[serde(default)]
    thumbnails: HashMap<String, String>,
}

impl CoverArtArchive {
    fn new(http: reqwest::Client) -> Self {
        Self { http }
    }

    async fn cover_for(&self, release: &CandidateRelease) -> Result<Option<String>, String> {
        if let Some(id) = release.id.as_deref() {
            if let Some(url) = self.lookup("release", id).await? {
                return Ok(Some(url));
            }
        }
        if let Some(rg_id) = release.release_group_id.as_deref() {
            return self.lookup("release-group", rg_id).await;
        }
        Ok(None)
    }

    async fn lookup(&self, kind: &str, mbid: &str) -> Result<Option<String>, String> {
        let url = format!("{CAA_BASE_URL}/{kind}/{mbid}");
        let resp = tokio::time::timeout(
            Duration::from_millis(REQUEST_TIMEOUT_MS),
            self.http.get(&url).send(),
        )
        .await
        .map_err(|_| "CAA timeout".to_string())?
        .map_err(|e| e.to_string())?;

        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status().as_u16()));
        }

        let body: CaaResp = resp.json().await.map_err(|e| e.to_string())?;
        let front = body.images.into_iter().find(|i| i.front);
        Ok(front.map(|f| {
            f.thumbnails
                .get("500")
                .cloned()
                .unwrap_or(f.image)
        }))
    }
}

// ─── File Locator & Fingerprinter (fpcalc + AcoustID) ──────────────────────

struct FileLocator {
    vlc: Arc<VlcClient>,
    memo: AsyncMutex<Option<(String, Option<AudioFileIdentity>)>>,
}

impl FileLocator {
    fn new(vlc: Arc<VlcClient>) -> Self {
        Self {
            vlc,
            memo: AsyncMutex::new(None),
        }
    }

    async fn file_for(&self, status: &VlcStatus) -> Option<AudioFileIdentity> {
        let plid = status.plid?;
        let token = format!(
            "{plid}|{}|{}",
            status.media.title.as_deref().unwrap_or(""),
            status.playback.duration
        );

        let mut guard = self.memo.lock().await;
        if let Some((ref prev_token, ref cached)) = *guard {
            if prev_token == &token {
                return cached.clone();
            }
        }

        let located = self.locate_uncached().await;
        *guard = Some((token, located.clone()));
        located
    }

    async fn locate_uncached(&self) -> Option<AudioFileIdentity> {
        let uri = self.vlc.get_current_file_uri().await?;
        if !uri.starts_with("file:") {
            return None;
        }
        let path = Url::parse(&uri).ok()?.to_file_path().ok()?;
        let meta = tokio::fs::metadata(&path).await.ok()?;
        if !meta.is_file() {
            return None;
        }
        let modified_at = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        Some(AudioFileIdentity {
            path: path.to_string_lossy().to_string(),
            size: meta.len(),
            modified_at,
        })
    }
}

#[derive(Deserialize)]
struct FpcalcJson {
    fingerprint: Option<String>,
    duration: Option<f64>,
}

struct Fpcalc {
    binary: Option<PathBuf>,
}

impl Fpcalc {
    fn discover(resource_dir: Option<&Path>) -> Self {
        let bin_name = if cfg!(windows) { "fpcalc.exe" } else { "fpcalc" };
        let platform_dir = if cfg!(windows) {
            "win32-x64"
        } else if cfg!(target_os = "macos") {
            "darwin-arm64"
        } else {
            "linux-x64"
        };

        let mut candidates = Vec::new();
        if let Some(res) = resource_dir {
            candidates.push(res.join("resources").join("bin").join(platform_dir).join(bin_name));
            candidates.push(res.join("bin").join(platform_dir).join(bin_name));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("resources").join("bin").join(platform_dir).join(bin_name));
                candidates.push(dir.join(bin_name));
            }
        }
        let found = candidates.into_iter().find(|p| p.is_file());
        if found.is_none() {
            logger::info("Audio fingerprinting is off: fpcalc binary not found");
        }
        Self { binary: found }
    }

    fn available(&self) -> bool {
        self.binary.is_some()
    }

    async fn fingerprint(&self, file_path: &str) -> Option<(String, f64)> {
        let bin = self.binary.as_ref()?;
        let mut cmd = tokio::process::Command::new(bin);
        cmd.arg("-json").arg(file_path);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let output = tokio::time::timeout(Duration::from_millis(FPCALC_TIMEOUT_MS), cmd.output())
            .await
            .ok()?
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let parsed: FpcalcJson = serde_json::from_slice(&output.stdout).ok()?;
        let fp = parsed.fingerprint.filter(|s| !s.is_empty())?;
        let dur = parsed.duration.filter(|d| d.is_finite() && *d > 0.0)?;
        Some((fp, dur))
    }
}

#[derive(Deserialize)]
struct AcoustIdResp {
    status: Option<String>,
    #[serde(default)]
    results: Vec<AcoustIdResult>,
    error: Option<AcoustIdError>,
}
#[derive(Deserialize)]
struct AcoustIdError {
    code: Option<u32>,
}
#[derive(Deserialize)]
struct AcoustIdResult {
    score: Option<f64>,
    #[serde(default)]
    recordings: Vec<AcoustIdRecording>,
}
#[derive(Deserialize)]
struct AcoustIdRecording {
    id: Option<String>,
    title: Option<String>,
    #[serde(default)]
    artists: Vec<AcoustIdArtist>,
    #[serde(default)]
    releasegroups: Vec<AcoustIdReleaseGroup>,
}
#[derive(Deserialize)]
struct AcoustIdArtist {
    name: Option<String>,
}
#[derive(Deserialize)]
struct AcoustIdReleaseGroup {
    id: Option<String>,
    title: Option<String>,
    #[serde(rename = "type")]
    rg_type: Option<String>,
    #[serde(default)]
    secondarytypes: Vec<String>,
}

struct AcoustIdClient {
    http: reqwest::Client,
    key: String,
    state: AsyncMutex<(Option<Instant>, i64, bool)>, // (last_req, cooldown_until, rejected)
}

impl AcoustIdClient {
    fn new(http: reqwest::Client, key: String) -> Self {
        Self {
            http,
            key,
            state: AsyncMutex::new((None, 0, false)),
        }
    }

    async fn available(&self) -> bool {
        let (_, cooldown, rejected) = *self.state.lock().await;
        !rejected && now_ms() >= cooldown
    }

    async fn lookup(&self, fp: &str, duration: f64) -> Option<Vec<FingerprintMatch>> {
        {
            let mut st = self.state.lock().await;
            if st.2 || now_ms() < st.1 {
                return None;
            }
            if let Some(prev) = st.0 {
                let min = Duration::from_millis(ACOUSTID_MIN_INTERVAL_MS);
                if prev.elapsed() < min {
                    tokio::time::sleep(min - prev.elapsed()).await;
                }
            }
            st.0 = Some(Instant::now());
        }

        let dur_str = duration.round().to_string();
        let params = [
            ("client", self.key.as_str()),
            ("duration", dur_str.as_str()),
            ("fingerprint", fp),
            ("meta", "recordings releasegroups"),
        ];

        let resp = match tokio::time::timeout(
            Duration::from_millis(ACOUSTID_TIMEOUT_MS),
            self.http.post(ACOUSTID_ENDPOINT).form(&params).send(),
        )
        .await
        {
            Ok(Ok(r)) if r.status().is_success() => r,
            _ => {
                self.state.lock().await.1 = now_ms() + ACOUSTID_COOLDOWN_MS;
                return None;
            }
        };

        let body: AcoustIdResp = match resp.json().await {
            Ok(b) => b,
            Err(_) => {
                self.state.lock().await.1 = now_ms() + ACOUSTID_COOLDOWN_MS;
                return None;
            }
        };

        if body.status.as_deref() == Some("error") {
            let code = body.error.and_then(|e| e.code);
            if matches!(code, Some(2 | 4)) {
                self.state.lock().await.2 = true;
                logger::warn("AcoustID rejected the configured key, audio identification is off");
                return None;
            }
            if code == Some(3) {
                return Some(Vec::new());
            }
            self.state.lock().await.1 = now_ms() + ACOUSTID_COOLDOWN_MS;
            return None;
        }

        let mut matches = Vec::new();
        for res in body.results {
            let Some(score) = res.score else { continue };
            for rec in res.recordings {
                let Some(id) = rec.id.filter(|s| !s.is_empty()) else {
                    continue;
                };
                let mut groups: Vec<AcoustIdReleaseGroup> = rec
                    .releasegroups
                    .into_iter()
                    .filter(|g| g.id.as_deref().map(|s| !s.is_empty()).unwrap_or(false))
                    .collect();
                groups.sort_by_key(|g| {
                    if g.rg_type.as_deref() == Some("Compilation")
                        || g.secondarytypes.iter().any(|s| s == "Compilation")
                    {
                        4
                    } else if g.rg_type.as_deref() == Some("Album") {
                        0
                    } else if g.rg_type.as_deref() == Some("EP") {
                        1
                    } else if g.rg_type.as_deref() == Some("Single") {
                        2
                    } else {
                        3
                    }
                });
                let releases = groups
                    .into_iter()
                    .map(|g| CandidateRelease {
                        id: None,
                        title: g.title.unwrap_or_default(),
                        date: None,
                        release_group_id: g.id,
                        cover_url: None,
                    })
                    .collect();
                let artists = rec
                    .artists
                    .into_iter()
                    .filter_map(|a| a.name)
                    .filter(|s| !s.is_empty())
                    .collect();
                let rank = matches.len();
                matches.push(FingerprintMatch {
                    score,
                    id,
                    title: rec.title.unwrap_or_default(),
                    artists,
                    releases,
                    rank,
                });
            }
        }

        Some(matches)
    }
}

// ─── Persistent Cache & MusicResolver ──────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnresolvedMusic {
    reason: String,
    expires_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<IdentifiedName>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct MusicCacheSchema {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    resolved: HashMap<String, MusicResult>,
    #[serde(default)]
    unresolved: HashMap<String, UnresolvedMusic>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn build_query(media: &VlcMedia) -> TrackQuery {
    let artist = media.artist.as_deref().unwrap_or("").trim();
    let (title, collaborators) = split_collaboration(media.title.as_deref().unwrap_or("").trim());
    let artists = if artist.is_empty() {
        Vec::new()
    } else {
        let mut v = vec![artist.to_string()];
        v.extend(collaborators);
        v
    };
    TrackQuery {
        artists,
        title,
        album: media
            .album
            .as_deref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    }
}

fn is_searchable(query: &TrackQuery) -> bool {
    if query.artists.is_empty() {
        return false;
    }
    if query.title.is_empty() || query.title == "Unknown" {
        return false;
    }
    !RE_AUDIO_EXT.is_match(&query.title)
}

fn parse_release_ts(date: Option<&str>) -> i64 {
    let Some(d) = date else {
        return i64::MAX;
    };
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(d) {
        return dt.timestamp_millis();
    }
    if let Ok(nd) = chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d") {
        return nd
            .and_hms_opt(0, 0, 0)
            .map(|dt| dt.and_utc().timestamp_millis())
            .unwrap_or(i64::MAX);
    }
    if d.len() == 4 {
        if let Ok(year) = d.parse::<i32>() {
            if let Some(nd) = chrono::NaiveDate::from_ymd_opt(year, 1, 1) {
                return nd
                    .and_hms_opt(0, 0, 0)
                    .map(|dt| dt.and_utc().timestamp_millis())
                    .unwrap_or(i64::MAX);
            }
        }
    }
    i64::MAX
}

fn order_releases(releases: &[CandidateRelease], album: Option<&str>) -> Vec<CandidateRelease> {
    let mut indexed: Vec<(usize, CandidateRelease)> =
        releases.iter().cloned().enumerate().collect();
    indexed.sort_by(|(idx_a, a), (idx_b, b)| {
        let alb_a = album_matches(album.unwrap_or(""), &a.title);
        let alb_b = album_matches(album.unwrap_or(""), &b.title);
        alb_b
            .cmp(&alb_a)
            .then_with(|| parse_release_ts(a.date.as_deref()).cmp(&parse_release_ts(b.date.as_deref())))
            .then_with(|| idx_a.cmp(idx_b))
    });
    indexed.into_iter().map(|(_, r)| r).collect()
}

struct MusicCacheState {
    resolved: HashMap<String, MusicResult>,
    resolved_order: VecDeque<String>,
    unresolved: HashMap<String, UnresolvedMusic>,
    unresolved_order: VecDeque<String>,
    inflight: HashMap<String, broadcast::Sender<StepOutcome>>,
}

pub struct MusicResolver {
    cache_path: PathBuf,
    itunes: ITunesProvider,
    musicbrainz: MusicBrainzProvider,
    cover_art: CoverArtArchive,
    overrides: Arc<OverrideStore>,
    locator: FileLocator,
    fpcalc: Fpcalc,
    acoustid: Option<AcoustIdClient>,
    state: Mutex<MusicCacheState>,
}

impl MusicResolver {
    pub fn new(
        http: reqwest::Client,
        overrides: Arc<OverrideStore>,
        vlc: Arc<VlcClient>,
        resource_dir: Option<&Path>,
    ) -> Arc<Self> {
        let dir = logger::data_dir();
        let _ = fs::create_dir_all(&dir);
        let cache_path = dir.join("music-cache.json");

        let mut schema = fs::read_to_string(&cache_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<MusicCacheSchema>(&raw).ok())
            .unwrap_or_default();
        if schema.version != CACHE_VERSION {
            schema = MusicCacheSchema {
                version: CACHE_VERSION,
                ..Default::default()
            };
        }

        let acoustid_key = option_env!("MAIN_VITE_ACOUSTID_KEY")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("MAIN_VITE_ACOUSTID_KEY")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });

        let acoustid = acoustid_key.map(|k| AcoustIdClient::new(http.clone(), k));
        let resolved_order = schema.resolved.keys().cloned().collect();
        let unresolved_order = schema.unresolved.keys().cloned().collect();

        Arc::new(Self {
            cache_path,
            itunes: ITunesProvider::new(http.clone()),
            musicbrainz: MusicBrainzProvider::new(http.clone()),
            cover_art: CoverArtArchive::new(http),
            overrides,
            locator: FileLocator::new(vlc),
            fpcalc: Fpcalc::discover(resource_dir),
            acoustid,
            state: Mutex::new(MusicCacheState {
                resolved: schema.resolved,
                resolved_order,
                unresolved: schema.unresolved,
                unresolved_order,
                inflight: HashMap::new(),
            }),
        })
    }

    fn persist(
        &self,
        resolved: &HashMap<String, MusicResult>,
        unresolved: &HashMap<String, UnresolvedMusic>,
    ) {
        let schema = MusicCacheSchema {
            version: CACHE_VERSION,
            resolved: resolved.clone(),
            unresolved: unresolved.clone(),
        };
        if let Ok(json) = serde_json::to_string(&schema) {
            let tmp = self.cache_path.with_extension("json.tmp");
            if fs::write(&tmp, json.as_bytes()).is_ok() {
                let _ = fs::rename(&tmp, &self.cache_path);
            }
        }
    }

    pub fn evict_override(&self, key: &str) {
        let snap = {
            let mut st = self.state.lock().unwrap();
            let prev_r = st.resolved.len();
            let prev_u = st.unresolved.len();
            st.resolved.retain(|k, _| !override_covers_track(k, key));
            st.unresolved.retain(|k, _| !override_covers_track(k, key));
            let r_keys: HashSet<String> = st.resolved.keys().cloned().collect();
            let u_keys: HashSet<String> = st.unresolved.keys().cloned().collect();
            st.resolved_order.retain(|k| r_keys.contains(k));
            st.unresolved_order.retain(|k| u_keys.contains(k));
            if st.resolved.len() != prev_r || st.unresolved.len() != prev_u {
                Some((st.resolved.clone(), st.unresolved.clone()))
            } else {
                None
            }
        };
        if let Some((r, u)) = snap {
            self.persist(&r, &u);
        }
    }

    async fn override_key_for(&self, status: &VlcStatus, query: &TrackQuery) -> Option<(String, String)> {
        let by_record = audio_override_key(query);
        if self.overrides.accepts(&by_record) {
            return Some(("metadata".into(), by_record));
        }
        let file = self.locator.file_for(status).await?;
        let by_file = file_override_key(&file.path);
        if self.overrides.accepts(&by_file) {
            Some(("file".into(), by_file))
        } else {
            None
        }
    }

    fn audio_override_draft(&self, key: &str) -> Option<OverrideDraft> {
        let saved = self.overrides.get(key)?;
        match saved.draft {
            OverrideDraft::Video { .. } => None,
            other => Some(other),
        }
    }

    fn cover_of(draft: &OverrideDraft) -> Option<String> {
        match draft {
            OverrideDraft::Audio { cover, .. } if !cover.is_empty() => Some(cover.clone()),
            OverrideDraft::UntaggedAudio { cover: Some(c), .. } if !c.is_empty() => Some(c.clone()),
            _ => None,
        }
    }

    pub async fn override_cover_for(&self, status: &VlcStatus) -> Option<String> {
        if status.media_type != "audio" {
            return None;
        }
        let (_, key) = self.override_key_for(status, &build_query(&status.media)).await?;
        let draft = self.audio_override_draft(&key)?;
        Self::cover_of(&draft)
    }

    pub async fn override_target_for(&self, status: &VlcStatus) -> Option<OverrideTarget> {
        if status.media_type != "audio" {
            return None;
        }
        let (kind, key) = self.override_key_for(status, &build_query(&status.media)).await?;
        let active = self.audio_override_draft(&key).is_some();
        Some(OverrideTarget { kind, key, active })
    }

    pub async fn corrected_tags_for(&self, status: &VlcStatus) -> Option<CorrectedTags> {
        if status.media_type != "audio" {
            return None;
        }
        let (kind, key) = self.override_key_for(status, &build_query(&status.media)).await?;
        if kind != "file" {
            return None;
        }

        if let Some(draft) = self.audio_override_draft(&key) {
            match draft {
                OverrideDraft::AsIs { .. } => {
                    return Some(CorrectedTags {
                        title: None,
                        artist: None,
                        source: "as-is".into(),
                    });
                }
                OverrideDraft::UntaggedAudio { title, artist, .. } => {
                    let t = title
                        .as_deref()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let a = artist
                        .as_deref()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    if t.is_some() || a.is_some() {
                        return Some(CorrectedTags {
                            title: t,
                            artist: a,
                            source: "correction".into(),
                        });
                    }
                }
                _ => {}
            }
        }

        let file = self.locator.file_for(status).await?;
        let fp_key = fingerprint_key(&file);
        let st = self.state.lock().unwrap();
        let name = if let Some(res) = st.resolved.get(&fp_key) {
            res.name.clone()
        } else if let Some(unres) = st.unresolved.get(&fp_key) {
            if unres.expires_at > now_ms() {
                unres.name.clone()
            } else {
                None
            }
        } else {
            None
        };

        name.map(|n| CorrectedTags {
            title: Some(n.title),
            artist: Some(n.artist),
            source: "identification".into(),
        })
    }

    pub async fn resolve(&self, status: &VlcStatus) -> Option<MusicResult> {
        if status.media_type != "audio" {
            return None;
        }

        let raw_query = build_query(&status.media);
        let target = self.override_key_for(status, &raw_query).await;
        let correction = target
            .as_ref()
            .and_then(|(_, key)| self.audio_override_draft(key));

        if let (Some((_, key)), Some(ref corr)) = (&target, &correction) {
            if let Some(cover) = Self::cover_of(corr) {
                return Some(MusicResult {
                    cover,
                    provider: "override".into(),
                    id: key.clone(),
                    name: None,
                });
            }
        }

        let query = match &correction {
            Some(OverrideDraft::UntaggedAudio { title, artist, .. }) => {
                let a = artist.as_deref().unwrap_or("").trim();
                let (t, collabs) = split_collaboration(title.as_deref().unwrap_or("").trim());
                TrackQuery {
                    artists: if a.is_empty() {
                        raw_query.artists.clone()
                    } else {
                        let mut v = vec![a.to_string()];
                        v.extend(collabs);
                        v
                    },
                    title: if t.is_empty() {
                        raw_query.title.clone()
                    } else {
                        t
                    },
                    album: raw_query.album.clone(),
                }
            }
            _ => raw_query,
        };

        let tag_key = music_key(&query);
        let by_tags = self
            .once(&tag_key, || self.resolve_by_tags(&query, &tag_key))
            .await;

        match by_tags {
            StepOutcome::Resolved(res) => return Some(res),
            StepOutcome::Unresolved(reason) => {
                if !matches!(
                    reason.as_str(),
                    "insufficient-tags" | "no-results" | "no-match"
                ) {
                    return None;
                }
            }
        }

        if matches!(correction, Some(OverrideDraft::AsIs { .. })) {
            return None;
        }

        self.resolve_by_audio(status, query.album.as_deref()).await
    }

    async fn once<F, Fut>(&self, key: &str, work: F) -> StepOutcome
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = StepOutcome>,
    {
        let rx_opt = {
            let mut st = self.state.lock().unwrap();
            if let Some(res) = st.resolved.get(key).cloned() {
                return StepOutcome::Resolved(res);
            }
            if let Some(unres) = st.unresolved.get(key) {
                if unres.expires_at > now_ms() {
                    return StepOutcome::Unresolved(unres.reason.clone());
                }
                st.unresolved.remove(key);
                st.unresolved_order.retain(|k| k != key);
            }
            if let Some(tx) = st.inflight.get(key) {
                Some(tx.subscribe())
            } else {
                let (tx, _) = broadcast::channel(1);
                st.inflight.insert(key.to_string(), tx);
                None
            }
        };

        if let Some(mut rx) = rx_opt {
            return rx
                .recv()
                .await
                .unwrap_or_else(|_| StepOutcome::Unresolved("provider-error".into()));
        }

        let outcome = work().await;

        let mut st = self.state.lock().unwrap();
        if let Some(tx) = st.inflight.remove(key) {
            let _ = tx.send(outcome.clone());
        }
        outcome
    }

    async fn resolve_by_tags(&self, query: &TrackQuery, key: &str) -> StepOutcome {
        if !is_searchable(query) {
            self.set_unresolved(key, "insufficient-tags", TTL_STABLE_MISS_MS, None);
            return StepOutcome::Unresolved("insufficient-tags".into());
        }

        let mut provider_failed = false;
        let mut saw_candidates = false;
        let mut identified_no_cover = false;

        // 1. iTunes
        match self.itunes.search(query).await {
            Err(e) => {
                logger::warn(format!("iTunes search failed: {e}"));
                provider_failed = true;
            }
            Ok(cands) if !cands.is_empty() => {
                saw_candidates = true;
                if let Some(best) = pick_best_recording(query, &cands) {
                    match self.artwork_for(best, query.album.as_deref()).await {
                        Ok(Some(cover)) => {
                            let res = MusicResult {
                                cover,
                                provider: best.provider.clone(),
                                id: best.id.clone(),
                                name: None,
                            };
                            self.set_resolved(key, res.clone());
                            return StepOutcome::Resolved(res);
                        }
                        Ok(None) => identified_no_cover = true,
                        Err(_) => provider_failed = true,
                    }
                }
            }
            Ok(_) => {}
        }

        // 2. MusicBrainz
        match self.musicbrainz.search(query).await {
            Err(e) => {
                logger::warn(format!("MusicBrainz search failed: {e}"));
                provider_failed = true;
            }
            Ok(cands) if !cands.is_empty() => {
                saw_candidates = true;
                if let Some(best) = pick_best_recording(query, &cands) {
                    match self.artwork_for(best, query.album.as_deref()).await {
                        Ok(Some(cover)) => {
                            let res = MusicResult {
                                cover,
                                provider: best.provider.clone(),
                                id: best.id.clone(),
                                name: None,
                            };
                            self.set_resolved(key, res.clone());
                            return StepOutcome::Resolved(res);
                        }
                        Ok(None) => identified_no_cover = true,
                        Err(_) => provider_failed = true,
                    }
                }
            }
            Ok(_) => {}
        }

        let (reason, ttl) = if identified_no_cover {
            ("no-cover", TTL_STABLE_MISS_MS)
        } else if provider_failed {
            ("provider-error", TTL_PROVIDER_ERROR_MS)
        } else if saw_candidates {
            ("no-match", TTL_STABLE_MISS_MS)
        } else {
            ("no-results", TTL_STABLE_MISS_MS)
        };

        self.set_unresolved(key, reason, ttl, None);
        StepOutcome::Unresolved(reason.into())
    }

    async fn resolve_by_audio(&self, status: &VlcStatus, album: Option<&str>) -> Option<MusicResult> {
        let acoustid = self.acoustid.as_ref()?;
        if !self.fpcalc.available() || !acoustid.available().await {
            return None;
        }
        let file = self.locator.file_for(status).await?;
        let fp_key = fingerprint_key(&file);

        let outcome = self
            .once(&fp_key, || async {
                let Some((fp, dur)) = self.fpcalc.fingerprint(&file.path).await else {
                    self.set_unresolved(&fp_key, "no-results", TTL_STABLE_MISS_MS, None);
                    return StepOutcome::Unresolved("no-results".into());
                };
                let Some(matches) = acoustid.lookup(&fp, dur).await else {
                    self.set_unresolved(&fp_key, "provider-error", TTL_PROVIDER_ERROR_MS, None);
                    return StepOutcome::Unresolved("provider-error".into());
                };
                if matches.is_empty() {
                    self.set_unresolved(&fp_key, "no-results", TTL_STABLE_MISS_MS, None);
                    return StepOutcome::Unresolved("no-results".into());
                }

                let (best, name) = match pick_identified(matches) {
                    Identification::Unidentified => {
                        self.set_unresolved(&fp_key, "no-match", TTL_STABLE_MISS_MS, None);
                        return StepOutcome::Unresolved("no-match".into());
                    }
                    Identification::CoverOnly(m) => (m, None),
                    Identification::Named(m) => {
                        let t = m.title.trim().to_string();
                        let a = m
                            .artists
                            .iter()
                            .map(|s| s.trim())
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(", ");
                        let nm = if !t.is_empty() && !a.is_empty() {
                            Some(IdentifiedName { title: t, artist: a })
                        } else {
                            None
                        };
                        (m, nm)
                    }
                };

                let candidate = RecordingCandidate {
                    provider: "acoustid".into(),
                    id: best.id.clone(),
                    title: best.title,
                    artists: best.artists,
                    releases: best.releases,
                    rank: best.rank,
                };

                match self.artwork_for(&candidate, album).await {
                    Ok(Some(cover)) => {
                        let res = MusicResult {
                            cover,
                            provider: "acoustid".into(),
                            id: candidate.id,
                            name,
                        };
                        self.set_resolved(&fp_key, res.clone());
                        StepOutcome::Resolved(res)
                    }
                    Ok(None) => {
                        self.set_unresolved(&fp_key, "no-cover", TTL_STABLE_MISS_MS, name);
                        StepOutcome::Unresolved("no-cover".into())
                    }
                    Err(_) => {
                        self.set_unresolved(&fp_key, "provider-error", TTL_PROVIDER_ERROR_MS, None);
                        StepOutcome::Unresolved("provider-error".into())
                    }
                }
            })
            .await;

        match outcome {
            StepOutcome::Resolved(res) => Some(res),
            StepOutcome::Unresolved(_) => None,
        }
    }

    async fn artwork_for(
        &self,
        candidate: &RecordingCandidate,
        album: Option<&str>,
    ) -> Result<Option<String>, String> {
        const MAX_REMOTE_PROBES: usize = 5;
        let mut tried_groups: HashSet<String> = HashSet::new();
        let mut probes = 0usize;

        for release in order_releases(&candidate.releases, album) {
            if let Some(url) = release.cover_url {
                return Ok(Some(url));
            }
            if probes >= MAX_REMOTE_PROBES {
                break;
            }
            let rg_id = release
                .release_group_id
                .filter(|id| !tried_groups.contains(id));
            if release.id.is_none() && rg_id.is_none() {
                continue;
            }
            if let Some(ref id) = rg_id {
                tried_groups.insert(id.clone());
            }
            probes += 1;

            let probe_release = CandidateRelease {
                id: release.id,
                title: release.title,
                date: release.date,
                release_group_id: rg_id,
                cover_url: None,
            };
            if let Some(cover) = self.cover_art.cover_for(&probe_release).await? {
                return Ok(Some(cover));
            }
        }
        Ok(None)
    }

    fn set_resolved(&self, key: &str, res: MusicResult) {
        let (r, u) = {
            let mut st = self.state.lock().unwrap();
            st.unresolved.remove(key);
            st.unresolved_order.retain(|k| k != key);
            st.resolved_order.retain(|k| k != key);
            while st.resolved.len() >= MAX_RESOLVED {
                if let Some(old) = st.resolved_order.pop_front() {
                    st.resolved.remove(&old);
                } else {
                    break;
                }
            }
            st.resolved.insert(key.to_string(), res);
            st.resolved_order.push_back(key.to_string());
            (st.resolved.clone(), st.unresolved.clone())
        };
        self.persist(&r, &u);
    }

    fn set_unresolved(&self, key: &str, reason: &str, ttl_ms: i64, name: Option<IdentifiedName>) {
        let (r, u) = {
            let mut st = self.state.lock().unwrap();
            st.unresolved_order.retain(|k| k != key);
            while st.unresolved.len() >= MAX_UNRESOLVED {
                if let Some(old) = st.unresolved_order.pop_front() {
                    st.unresolved.remove(&old);
                } else {
                    break;
                }
            }
            st.unresolved.insert(
                key.to_string(),
                UnresolvedMusic {
                    reason: reason.into(),
                    expires_at: now_ms() + ttl_ms,
                    name,
                },
            );
            st.unresolved_order.push_back(key.to_string());
            (st.resolved.clone(), st.unresolved.clone())
        };
        self.persist(&r, &u);
    }
}

// ─── ArtworkResolver (combines Override -> FileCover -> MusicCatalog) ──────

pub struct ArtworkResolver {
    cover: Arc<CoverResolver>,
    music: Arc<MusicResolver>,
}

impl ArtworkResolver {
    pub fn new(cover: Arc<CoverResolver>, music: Arc<MusicResolver>) -> Arc<Self> {
        Arc::new(Self { cover, music })
    }

    pub async fn resolve(&self, status: &VlcStatus) -> Option<String> {
        if let Some(corrected) = self.music.override_cover_for(status).await {
            return Some(corrected);
        }

        match self.cover.fetch(Some(status)).await {
            CoverOutcome::Published(url) => Some(url),
            CoverOutcome::PublishFailed => None,
            CoverOutcome::NoArtwork => self.music.resolve(status).await.map(|r| r.cover),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_collaborations_cleanly() {
        let (t, c) = split_collaboration("Love the Way You Lie (feat. Rihanna)");
        assert_eq!(t, "Love the Way You Lie");
        assert_eq!(c, vec!["Rihanna"]);

        let (t2, c2) = split_collaboration("Bailando con Lobos");
        assert_eq!(t2, "Bailando con Lobos");
        assert!(c2.is_empty());
    }

    #[test]
    fn override_eviction_matches_track_keys() {
        let q = TrackQuery {
            artists: vec!["Daft Punk".into(), "Pharrell Williams".into()],
            title: "Get Lucky".into(),
            album: Some("Random Access Memories".into()),
        };
        let tk = music_key(&q);
        let ov = audio_override_key(&q);
        assert!(override_covers_track(&tk, &ov));
        assert!(!override_covers_track(&tk, "audio:daft punk|discovery"));
    }

    #[test]
    fn scorer_prefers_solo_over_collab_when_tag_is_solo() {
        let query = TrackQuery {
            artists: vec!["Christian Nodal".into()],
            title: "Probablemente".into(),
            album: None,
        };
        let cands = vec![
            RecordingCandidate {
                provider: "itunes".into(),
                id: "1".into(),
                title: "Probablemente".into(),
                artists: vec!["Christian Nodal".into(), "David Bisbal".into()],
                releases: vec![],
                rank: 0,
            },
            RecordingCandidate {
                provider: "itunes".into(),
                id: "2".into(),
                title: "Probablemente".into(),
                artists: vec!["Christian Nodal".into()],
                releases: vec![],
                rank: 1,
            },
        ];
        let best = pick_best_recording(&query, &cands).unwrap();
        assert_eq!(best.id, "2");
    }
}
