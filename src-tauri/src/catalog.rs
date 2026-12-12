use crate::logger;
use crate::models::{OverrideDraft, OverrideTarget, VlcStatus};
use crate::overrides::OverrideStore;
use crate::similarity::{dice_similarity, normalize};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, Mutex as AsyncMutex};

const ANILIST_ENDPOINT: &str = "https://graphql.anilist.co";
const ANILIST_MIN_INTERVAL_MS: u64 = 250;
const ANILIST_TIMEOUT_MS: u64 = 5_000;

const IDENTITY_GATE_THRESHOLD: f64 = 0.92;
const TITLE_WEIGHT: f64 = 0.4;
const YEAR_WEIGHT: f64 = 0.25;
const MEDIA_KIND_WEIGHT: f64 = 0.2;
const SEASON_WEIGHT: f64 = 0.15;
const SEASON_MISMATCH_SCORE: f64 = 0.3;
const SCORE_THRESHOLD: f64 = 0.55;

const CACHE_VERSION: u32 = 1;
const MAX_RESOLVED: usize = 200;
const MAX_UNRESOLVED: usize = 500;
const TTL_PROVIDER_ERROR_MS: i64 = 5_000;
const TTL_STABLE_MISS_MS: i64 = 24 * 60 * 60 * 1000;

const ANILIST_QUERY: &str = r#"
query ($search: String) {
  Page(page: 1, perPage: 5) {
    media(search: $search, type: ANIME) {
      id
      title { romaji english native }
      synonyms
      startDate { year }
      format
      coverImage { large }
    }
  }
}
"#;

// ─── Video filename parser ─────────────────────────────────────────────────

static RE_EXT: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\.(?:mkv|mp4|avi|mov|wmv|flv|webm|m4v|mpg|mpeg|ts|m2ts|ogm|vob)$").unwrap()
});
static RE_GROUP_PREFIX: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\[[^\]]+\]").unwrap());
static RE_SEASON_EP: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\bS(\d{1,2})\s*E(\d{1,3})\b").unwrap());
static RE_X_EP: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\b(\d{1,2})x(\d{1,3})\b").unwrap());
static RE_FANSUB_EP: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?:\s+-\s+|\s+EP?\.?\s*)(\d{1,4})(?:v\d)?(?:\s|$|\[|\()").unwrap());
static RE_YEAR: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b((?:19|20)\d{2})\b").unwrap());
static RE_TECH_CUT: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:2160p|1080p|720p|480p|4k|uhd|hdr10?|dv|bluray|bdrip|brrip|web-?dl|webrip|hdtv|dvdrip|remux|x264|x265|h\.?264|h\.?265|hevc|av1|aac|ac3|dts|flac|10bit|dual[\s._-]?audio|multi|proper|repack)\b|\[[^\]]*\]|\([^)]*(?:1080|720|480|bd|web|flac|aac|hevc|x26|10bit|dual)[^)]*\))",
    )
    .unwrap()
});
static RE_LEADING_DASH: Lazy<Regex> = Lazy::new(|| Regex::new(r"^-\s*").unwrap());
static RE_TRAILING_PAREN: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s*\([^)]*\)\s*$").unwrap());
static RE_TRAILING_OPEN: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s*[(\[{]\s*$").unwrap());
static RE_TRAILING_SEASON: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\s+(?:(?:season|part)\s*(\d{1,2})|s(\d{1,2})|(\d{1,2})(?:st|nd|rd|th)\s+season)\s*$")
        .unwrap()
});
static RE_MULTI_SPACE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static RE_NUM_SEASON_1: Lazy<Regex> =
    Lazy::new(|| Regex::new(r" (?:season|part|cour) (\d{1,2})$").unwrap());
static RE_NUM_SEASON_2: Lazy<Regex> =
    Lazy::new(|| Regex::new(r" (\d{1,2})(?:st|nd|rd|th) season$").unwrap());
static RE_NUM_SEASON_3: Lazy<Regex> = Lazy::new(|| Regex::new(r" ([2-9])$").unwrap());
static RE_ROMAN_SEASON: Lazy<Regex> =
    Lazy::new(|| Regex::new(r" (ii|iii|iv|vi|vii|viii|ix)$").unwrap());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoSignal {
    Fansub,
    Ambiguous,
    Western,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVideo {
    pub title: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub year: Option<u32>,
    pub signal: VideoSignal,
}

fn classify_signal(filename: &str) -> VideoSignal {
    let has_group = RE_GROUP_PREFIX.is_match(filename);
    let has_sxxexx = RE_SEASON_EP.is_match(filename);
    if has_group && has_sxxexx {
        VideoSignal::Ambiguous
    } else if has_group {
        VideoSignal::Fansub
    } else {
        VideoSignal::Western
    }
}

fn take_trailing_season(title: &str) -> Option<(u32, String)> {
    let caps = RE_TRAILING_SEASON.captures(title)?;
    let num_str = caps
        .get(1)
        .or_else(|| caps.get(2))
        .or_else(|| caps.get(3))?
        .as_str();
    let season: u32 = num_str.parse().ok()?;
    let stripped = RE_TRAILING_SEASON.replace(title, "").trim().to_string();
    if stripped.is_empty() {
        return None;
    }
    Some((season, stripped))
}

fn clean_title(raw: &str) -> String {
    let s = RE_GROUP_PREFIX.replace(raw, "");
    let s = s.trim();
    let s = RE_LEADING_DASH.replace(s, "");
    let s = RE_TRAILING_PAREN.replace(&s, "");
    let s = RE_TRAILING_OPEN.replace(&s, "");
    let s = s.trim().trim_end_matches(['-', '_', '.', ' ']);
    RE_MULTI_SPACE.replace_all(s, " ").trim().to_string()
}

pub fn parse_video(filename: &str) -> ParsedVideo {
    let signal = classify_signal(filename);
    let base = RE_EXT.replace(filename.trim(), "").to_string();
    let without_group = RE_GROUP_PREFIX.replace(&base, "").trim().to_string();

    let mut season: Option<u32> = None;
    let mut episode: Option<u32> = None;
    let mut cut_at: Option<usize> = None;

    if let Some(caps) = RE_SEASON_EP.captures(&without_group) {
        season = caps.get(1).and_then(|m| m.as_str().parse().ok());
        episode = caps.get(2).and_then(|m| m.as_str().parse().ok());
        cut_at = caps.get(0).map(|m| m.start());
    } else if let Some(caps) = RE_X_EP.captures(&without_group) {
        season = caps.get(1).and_then(|m| m.as_str().parse().ok());
        episode = caps.get(2).and_then(|m| m.as_str().parse().ok());
        cut_at = caps.get(0).map(|m| m.start());
    } else if matches!(signal, VideoSignal::Fansub | VideoSignal::Ambiguous) {
        if let Some(caps) = RE_FANSUB_EP.captures(&without_group) {
            episode = caps.get(1).and_then(|m| m.as_str().parse().ok());
            cut_at = caps.get(0).map(|m| m.start());
        }
    }

    let mut working = match cut_at {
        Some(idx) => without_group[..idx].to_string(),
        None => without_group.clone(),
    };

    // Strip release tags / resolution / codec suffixes
    if let Some(m) = RE_TECH_CUT.find(&working) {
        if m.start() > 0 {
            working.truncate(m.start());
        }
    }

    // Replace dots/underscores used as word separators when no spaces exist or mostly dots/underscores
    let normalized_seps = if working.contains('.') && !working.contains(' ') {
        working.replace(['.', '_'], " ")
    } else {
        working.replace('_', " ")
    };

    let mut title = clean_title(&normalized_seps);

    // Extract year if present in the filename (avoiding 4-digit hex hashes inside [ABCDEF12] or 1080/2160)
    let mut year: Option<u32> = None;
    if let Some(caps) = RE_YEAR.captures(&normalized_seps) {
        if let Ok(y) = caps[1].parse::<u32>() {
            if (1920..=2035).contains(&y) {
                year = Some(y);
                let idx = caps.get(0).unwrap().start();
                if idx > 0 {
                    let before_year = clean_title(&normalized_seps[..idx]);
                    if !before_year.is_empty() {
                        title = before_year;
                    }
                }
            }
        }
    } else if let Some(caps) = RE_YEAR.captures(&without_group) {
        if let Ok(y) = caps[1].parse::<u32>() {
            if (1920..=2035).contains(&y) {
                year = Some(y);
            }
        }
    }

    let treat_as_tv =
        matches!(signal, VideoSignal::Fansub | VideoSignal::Ambiguous) || season.is_some() || episode.is_some();

    if treat_as_tv && season.is_none() {
        if let Some((s, stripped)) = take_trailing_season(&title) {
            season = Some(s);
            title = stripped;
        }
    }

    if let Some(y) = year {
        let suffix = format!(" {y}");
        if title.ends_with(&suffix) {
            title = title[..title.len() - suffix.len()].trim().to_string();
        }
    }

    ParsedVideo {
        title: clean_title(&title),
        season,
        episode,
        year,
        signal,
    }
}

pub fn catalog_key(parsed: &ParsedVideo) -> String {
    if let Some(season) = parsed.season {
        return format!("tv:{}|{season}", parsed.title);
    }
    if let Some(year) = parsed.year {
        return format!("movie:{}|{year}", parsed.title);
    }
    format!("video:{}", parsed.title)
}

// ─── Scorer ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Candidate {
    pub title: String,
    pub aliases: Vec<String>,
    pub year: Option<u32>,
    pub media_kind: String, // "tv" | "movie"
    pub poster_url: Option<String>,
}

fn read_season_marker(norm: &str) -> Option<(u32, String)> {
    for re in [&*RE_NUM_SEASON_1, &*RE_NUM_SEASON_2, &*RE_NUM_SEASON_3] {
        if let Some(caps) = re.captures(norm) {
            let m0 = caps.get(0)?;
            let base = &norm[..m0.start()];
            if !base.is_empty() {
                if let Ok(s) = caps[1].parse::<u32>() {
                    return Some((s, base.to_string()));
                }
            }
        }
    }
    if let Some(caps) = RE_ROMAN_SEASON.captures(norm) {
        let m0 = caps.get(0)?;
        let base = &norm[..m0.start()];
        let s = match &caps[1] {
            "ii" => 2,
            "iii" => 3,
            "iv" => 4,
            "vi" => 6,
            "vii" => 7,
            "viii" => 8,
            "ix" => 9,
            _ => return None,
        };
        if !base.is_empty() {
            return Some((s, base.to_string()));
        }
    }
    None
}

fn best_similarity(target: &str, names: &[String]) -> f64 {
    names
        .iter()
        .map(|n| dice_similarity(target, n))
        .fold(0.0_f64, f64::max)
}

pub fn pick_best<'a>(parsed: &ParsedVideo, candidates: &'a [Candidate]) -> Option<&'a Candidate> {
    let target = normalize(&parsed.title);
    if target.is_empty() {
        return None;
    }
    let expected_season = parsed.season.unwrap_or(1);
    let has_episode_info = parsed.season.is_some() || parsed.episode.is_some();

    let mut best: Option<&Candidate> = None;
    let mut best_score = -1.0_f64;

    for cand in candidates {
        if cand.media_kind == "movie" && has_episode_info {
            continue;
        }

        let mut season = 1u32;
        let mut names = Vec::new();
        let mut base_names = Vec::new();

        for raw in std::iter::once(&cand.title).chain(cand.aliases.iter()) {
            let norm = normalize(raw);
            if norm.is_empty() {
                continue;
            }
            if let Some((s, base)) = read_season_marker(&norm) {
                season = season.max(s);
                base_names.push(base);
            }
            names.push(norm);
        }

        let season_matches = season == expected_season;
        let name_sim = best_similarity(&target, &names);
        let base_sim = best_similarity(&target, &base_names);

        let passes_gate = name_sim >= IDENTITY_GATE_THRESHOLD
            || (season_matches && base_sim >= IDENTITY_GATE_THRESHOLD);
        if !passes_gate {
            continue;
        }

        let y_score = match (parsed.year, cand.year) {
            (Some(py), Some(cy)) => match py.abs_diff(cy) {
                0 => 1.0,
                1 => 0.8,
                _ => 0.2,
            },
            _ => 0.5,
        };

        let mk_score = if !has_episode_info {
            0.5
        } else if cand.media_kind == "tv" {
            1.0
        } else {
            0.0
        };

        let score = name_sim.max(base_sim) * TITLE_WEIGHT
            + y_score * YEAR_WEIGHT
            + mk_score * MEDIA_KIND_WEIGHT
            + if season_matches { 1.0 } else { SEASON_MISMATCH_SCORE } * SEASON_WEIGHT;

        if score > best_score {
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

// ─── AniList provider ──────────────────────────────────────────────────────

#[derive(Deserialize)]
struct AniListResp {
    data: Option<AniListData>,
}
#[derive(Deserialize)]
struct AniListData {
    #[serde(rename = "Page")]
    page: Option<AniListPage>,
}
#[derive(Deserialize)]
struct AniListPage {
    media: Vec<AniListMedia>,
}
#[derive(Deserialize)]
struct AniListMedia {
    title: AniListTitle,
    #[serde(default)]
    synonyms: Vec<String>,
    #[serde(rename = "startDate")]
    start_date: Option<AniListDate>,
    format: Option<String>,
    #[serde(rename = "coverImage")]
    cover_image: Option<AniListCover>,
}
#[derive(Deserialize)]
struct AniListTitle {
    romaji: Option<String>,
    english: Option<String>,
    native: Option<String>,
}
#[derive(Deserialize)]
struct AniListDate {
    year: Option<u32>,
}
#[derive(Deserialize)]
struct AniListCover {
    large: Option<String>,
}

struct AniListProvider {
    http: reqwest::Client,
    last_request: AsyncMutex<Option<Instant>>,
}

impl AniListProvider {
    fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            last_request: AsyncMutex::new(None),
        }
    }

    async fn search(&self, query: &str) -> Result<Vec<Candidate>, String> {
        {
            let mut last = self.last_request.lock().await;
            if let Some(prev) = *last {
                let min = Duration::from_millis(ANILIST_MIN_INTERVAL_MS);
                if prev.elapsed() < min {
                    tokio::time::sleep(min - prev.elapsed()).await;
                }
            }
            *last = Some(Instant::now());
        }

        let body = serde_json::json!({
            "query": ANILIST_QUERY,
            "variables": { "search": query }
        });

        let resp = tokio::time::timeout(
            Duration::from_millis(ANILIST_TIMEOUT_MS),
            self.http.post(ANILIST_ENDPOINT).json(&body).send(),
        )
        .await
        .map_err(|_| "AniList timeout".to_string())?
        .map_err(|e| e.to_string())?;

        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status().as_u16()));
        }

        let parsed: AniListResp = resp.json().await.map_err(|e| e.to_string())?;
        let media_list = parsed
            .data
            .and_then(|d| d.page)
            .map(|p| p.media)
            .unwrap_or_default();

        Ok(media_list
            .into_iter()
            .map(|m| {
                let primary = m
                    .title
                    .romaji
                    .clone()
                    .or_else(|| m.title.english.clone())
                    .or_else(|| m.title.native.clone())
                    .unwrap_or_else(|| "Unknown".into());
                let mut aliases = Vec::new();
                for opt in [m.title.english, m.title.native] {
                    if let Some(a) = opt {
                        if !a.is_empty() && a != primary {
                            aliases.push(a);
                        }
                    }
                }
                for syn in m.synonyms {
                    if !syn.is_empty() && syn != primary {
                        aliases.push(syn);
                    }
                }
                Candidate {
                    title: primary,
                    aliases,
                    year: m.start_date.and_then(|d| d.year),
                    media_kind: if m.format.as_deref() == Some("MOVIE") {
                        "movie".into()
                    } else {
                        "tv".into()
                    },
                    poster_url: m.cover_image.and_then(|c| c.large),
                }
            })
            .collect())
    }
}

// ─── Persistent cache & Resolver ───────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedWork {
    pub title: String,
    pub poster: Option<String>,
    pub media_kind: String,
}

#[derive(Debug, Clone)]
pub struct CatalogResult {
    pub title: String,
    pub poster: Option<String>,
    pub media_kind: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnresolvedEntry {
    reason: String,
    expires_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CatalogCacheSchema {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    resolved: HashMap<String, CachedWork>,
    #[serde(default)]
    unresolved: HashMap<String, UnresolvedEntry>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

struct CatalogCacheState {
    resolved: HashMap<String, CachedWork>,
    resolved_order: VecDeque<String>,
    unresolved: HashMap<String, UnresolvedEntry>,
    unresolved_order: VecDeque<String>,
    inflight: HashMap<String, broadcast::Sender<Option<CachedWork>>>,
}

pub struct CatalogResolver {
    cache_path: PathBuf,
    anilist: AniListProvider,
    overrides: Arc<OverrideStore>,
    state: Mutex<CatalogCacheState>,
}

impl CatalogResolver {
    pub fn new(http: reqwest::Client, overrides: Arc<OverrideStore>) -> Arc<Self> {
        let dir = logger::data_dir();
        let _ = fs::create_dir_all(&dir);
        let cache_path = dir.join("catalog-cache.json");

        let mut schema = fs::read_to_string(&cache_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<CatalogCacheSchema>(&raw).ok())
            .unwrap_or_default();
        if schema.version != CACHE_VERSION {
            schema = CatalogCacheSchema {
                version: CACHE_VERSION,
                ..Default::default()
            };
        }

        let resolved_order: VecDeque<String> = schema.resolved.keys().cloned().collect();
        let unresolved_order: VecDeque<String> = schema.unresolved.keys().cloned().collect();

        Arc::new(Self {
            cache_path,
            anilist: AniListProvider::new(http),
            overrides,
            state: Mutex::new(CatalogCacheState {
                resolved: schema.resolved,
                resolved_order,
                unresolved: schema.unresolved,
                unresolved_order,
                inflight: HashMap::new(),
            }),
        })
    }

    fn persist(&self, resolved: &HashMap<String, CachedWork>, unresolved: &HashMap<String, UnresolvedEntry>) {
        let schema = CatalogCacheSchema {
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
            let a = st.resolved.remove(key).is_some();
            let b = st.unresolved.remove(key).is_some();
            st.resolved_order.retain(|k| k != key);
            st.unresolved_order.retain(|k| k != key);
            if a || b {
                Some((st.resolved.clone(), st.unresolved.clone()))
            } else {
                None
            }
        };
        if let Some((r, u)) = snap {
            self.persist(&r, &u);
        }
    }

    pub fn override_target_for(&self, status: &VlcStatus) -> Option<OverrideTarget> {
        if status.media_type != "video" {
            return None;
        }
        let title = status.media.title.as_deref().filter(|s| !s.is_empty())?;
        let key = catalog_key(&parse_video(title));
        if !self.overrides.accepts(&key) {
            return None;
        }
        let active = matches!(
            self.overrides.get(&key).map(|o| o.draft),
            Some(OverrideDraft::Video { .. })
        );
        Some(OverrideTarget {
            kind: "metadata".into(),
            key,
            active,
        })
    }

    pub async fn resolve(&self, status: &VlcStatus) -> Option<CatalogResult> {
        if status.media_type != "video" {
            return None;
        }
        let title = status.media.title.as_deref().filter(|s| !s.is_empty())?;
        let parsed = parse_video(title);
        let key = catalog_key(&parsed);

        if let Some(saved) = self.overrides.get(&key) {
            if let OverrideDraft::Video {
                title: ov_title,
                cover,
                media_kind,
                ..
            } = saved.draft
            {
                let parsed_kind = if parsed.season.is_some() || parsed.episode.is_some() {
                    "tv"
                } else {
                    "movie"
                };
                return Some(CatalogResult {
                    title: ov_title
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| parsed.title.clone()),
                    poster: cover,
                    media_kind: media_kind.unwrap_or_else(|| parsed_kind.into()),
                    season: parsed.season,
                    episode: parsed.episode,
                });
            }
        }

        let rx_opt = {
            let mut st = self.state.lock().unwrap();
            if let Some(work) = st.resolved.get(&key).cloned() {
                return Some(CatalogResult {
                    title: work.title,
                    poster: work.poster,
                    media_kind: work.media_kind,
                    season: parsed.season,
                    episode: parsed.episode,
                });
            }
            if let Some(unres) = st.unresolved.get(&key) {
                if unres.expires_at > now_ms() {
                    return None;
                }
                st.unresolved.remove(&key);
                st.unresolved_order.retain(|k| k != &key);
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
            return rx.recv().await.ok().flatten().map(|w| CatalogResult {
                title: w.title,
                poster: w.poster,
                media_kind: w.media_kind,
                season: parsed.season,
                episode: parsed.episode,
            });
        }

        let work = self.resolve_uncached(&parsed, &key).await;

        let mut st = self.state.lock().unwrap();
        if let Some(tx) = st.inflight.remove(&key) {
            let _ = tx.send(work.clone());
        }

        work.map(|w| CatalogResult {
            title: w.title,
            poster: w.poster,
            media_kind: w.media_kind,
            season: parsed.season,
            episode: parsed.episode,
        })
    }

    async fn resolve_uncached(&self, parsed: &ParsedVideo, key: &str) -> Option<CachedWork> {
        if parsed.title.is_empty() {
            self.set_unresolved(key, "parse-invalid", TTL_STABLE_MISS_MS);
            return None;
        }
        if parsed.signal == VideoSignal::Western {
            self.set_unresolved(key, "no-results", TTL_STABLE_MISS_MS);
            return None;
        }

        match self.anilist.search(&parsed.title).await {
            Err(e) => {
                logger::warn(format!("AniList search failed: {e}"));
                self.set_unresolved(key, "provider-error", TTL_PROVIDER_ERROR_MS);
                None
            }
            Ok(candidates) if candidates.is_empty() => {
                self.set_unresolved(key, "no-results", TTL_STABLE_MISS_MS);
                None
            }
            Ok(candidates) => match pick_best(parsed, &candidates) {
                None => {
                    self.set_unresolved(key, "no-match", TTL_STABLE_MISS_MS);
                    None
                }
                Some(best) => {
                    let work = CachedWork {
                        title: best.title.clone(),
                        poster: best.poster_url.clone(),
                        media_kind: best.media_kind.clone(),
                    };
                    self.set_resolved(key, work.clone());
                    Some(work)
                }
            },
        }
    }

    fn set_resolved(&self, key: &str, work: CachedWork) {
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
            st.resolved.insert(key.to_string(), work);
            st.resolved_order.push_back(key.to_string());
            (st.resolved.clone(), st.unresolved.clone())
        };
        self.persist(&r, &u);
    }

    fn set_unresolved(&self, key: &str, reason: &str, ttl_ms: i64) {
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
                UnresolvedEntry {
                    reason: reason.into(),
                    expires_at: now_ms() + ttl_ms,
                },
            );
            st.unresolved_order.push_back(key.to_string());
            (st.resolved.clone(), st.unresolved.clone())
        };
        self.persist(&r, &u);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fansub_and_western_filenames() {
        let p = parse_video("[SubsPlease] Sousou no Frieren - 12 (1080p) [ABC12345].mkv");
        assert_eq!(p.signal, VideoSignal::Fansub);
        assert_eq!(p.title, "Sousou no Frieren");
        assert_eq!(p.episode, Some(12));
        assert_eq!(p.season, None);

        let p2 = parse_video("Breaking.Bad.S05E14.1080p.BluRay.x264.mkv");
        assert_eq!(p2.signal, VideoSignal::Western);
        assert_eq!(p2.title, "Breaking Bad");
        assert_eq!(p2.season, Some(5));
        assert_eq!(p2.episode, Some(14));

        let p3 = parse_video("[Erai-raws] Jujutsu Kaisen Season 2 - 05 [1080p].mkv");
        assert_eq!(p3.title, "Jujutsu Kaisen");
        assert_eq!(p3.season, Some(2));
        assert_eq!(p3.episode, Some(5));

        let p4 = parse_video("Inception.2010.1080p.BluRay.mkv");
        assert_eq!(p4.title, "Inception");
        assert_eq!(p4.year, Some(2010));
        assert_eq!(p4.season, None);
    }

    #[test]
    fn scorer_matches_sequel_season() {
        let parsed = parse_video("[SubsPlease] Jujutsu Kaisen Season 2 - 05.mkv");
        let candidates = vec![
            Candidate {
                title: "Jujutsu Kaisen".into(),
                aliases: vec![],
                year: Some(2020),
                media_kind: "tv".into(),
                poster_url: Some("https://img/s1.jpg".into()),
            },
            Candidate {
                title: "Jujutsu Kaisen 2nd Season".into(),
                aliases: vec!["Jujutsu Kaisen Season 2".into()],
                year: Some(2023),
                media_kind: "tv".into(),
                poster_url: Some("https://img/s2.jpg".into()),
            },
        ];
        let best = pick_best(&parsed, &candidates).unwrap();
        assert_eq!(best.poster_url.as_deref(), Some("https://img/s2.jpg"));
    }
}
