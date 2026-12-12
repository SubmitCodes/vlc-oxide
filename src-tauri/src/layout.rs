use crate::models::{
    LayoutLine, LayoutPiece, MusicLayout, MusicLayoutChoice, VideoLayout, VideoLayoutChoice,
};
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::HashMap;

static WHITESPACE_RUN: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static OPENS: Lazy<Regex> = Lazy::new(|| Regex::new(r"[(\[\{]$").unwrap());
static CLOSES: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[)\]\},.;:!?]").unwrap());

fn value_piece(name: &str) -> LayoutPiece {
    LayoutPiece::Value {
        name: name.to_string(),
    }
}

fn text_piece(text: &str) -> LayoutPiece {
    LayoutPiece::Text {
        text: text.to_string(),
    }
}

pub fn default_music_layout() -> MusicLayout {
    MusicLayout {
        activity_name: vec![],
        details: vec![value_piece("title")],
        state: vec![text_piece("by"), value_piece("artist")],
        large_text: vec![value_piece("album")],
    }
}

pub fn default_video_layout() -> VideoLayout {
    VideoLayout {
        details: vec![value_piece("title")],
        state: vec![value_piece("episodeInfo"), value_piece("year")],
    }
}

fn clean_line(line: &[LayoutPiece]) -> LayoutLine {
    line.iter()
        .filter(|p| match p {
            LayoutPiece::Value { name } => !name.trim().is_empty(),
            LayoutPiece::Text { text } => !text.trim().is_empty(),
        })
        .cloned()
        .collect()
}

pub fn resolve_music_layout(choice: Option<&MusicLayoutChoice>) -> MusicLayout {
    match choice {
        Some(MusicLayoutChoice::Custom { layout }) => MusicLayout {
            activity_name: clean_line(&layout.activity_name),
            details: clean_line(&layout.details),
            state: clean_line(&layout.state),
            large_text: clean_line(&layout.large_text),
        },
        _ => default_music_layout(),
    }
}

pub fn resolve_video_layout(choice: Option<&VideoLayoutChoice>) -> VideoLayout {
    match choice {
        Some(VideoLayoutChoice::Custom { layout }) => VideoLayout {
            details: clean_line(&layout.details),
            state: clean_line(&layout.state),
        },
        _ => default_video_layout(),
    }
}

pub struct VideoFacts {
    pub title: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub year: Option<u32>,
}

fn episode_marker(season: Option<u32>, episode: Option<u32>) -> String {
    match (season, episode) {
        (Some(s), Some(e)) => format!("S{s}E{e}"),
        (Some(s), None) => format!("Season {s}"),
        (None, Some(e)) => format!("Episode {e}"),
        (None, None) => String::new(),
    }
}

pub fn video_variables(facts: &VideoFacts) -> HashMap<String, String> {
    let episode_info = episode_marker(facts.season, facts.episode);
    let mut vars = HashMap::new();
    vars.insert("title".into(), facts.title.clone());
    vars.insert("episodeInfo".into(), episode_info.clone());
    if let Some(s) = facts.season {
        vars.insert("season".into(), s.to_string());
    }
    if let Some(e) = facts.episode {
        vars.insert("episode".into(), e.to_string());
    }
    if episode_info.is_empty() {
        if let Some(y) = facts.year {
            vars.insert("year".into(), y.to_string());
        }
    }
    vars
}

fn drawn_value(name: &str, vars: &HashMap<String, String>) -> String {
    vars.get(name)
        .map(|v| v.trim().to_string())
        .unwrap_or_default()
}

fn carried(values: &[Option<String>], index: usize) -> bool {
    for after in (index + 1)..values.len() {
        if let Some(held) = &values[after] {
            return !held.is_empty();
        }
    }
    for before in (0..index).rev() {
        if let Some(held) = &values[before] {
            return !held.is_empty();
        }
    }
    true
}

pub fn render_line(line: &[LayoutPiece], vars: &HashMap<String, String>) -> String {
    let values: Vec<Option<String>> = line
        .iter()
        .map(|p| match p {
            LayoutPiece::Value { name } => Some(drawn_value(name, vars)),
            LayoutPiece::Text { .. } => None,
        })
        .collect();

    let mut parts: Vec<String> = Vec::new();
    for (idx, piece) in line.iter().enumerate() {
        match piece {
            LayoutPiece::Value { .. } => {
                if let Some(held) = &values[idx] {
                    if !held.is_empty() {
                        parts.push(held.clone());
                    }
                }
            }
            LayoutPiece::Text { text } => {
                let words = text.trim();
                if !words.is_empty() && carried(&values, idx) {
                    parts.push(words.to_string());
                }
            }
        }
    }

    let mut joined = String::new();
    for part in parts {
        if joined.is_empty() {
            joined.push_str(&part);
        } else if OPENS.is_match(&joined) || CLOSES.is_match(&part) {
            joined.push_str(&part);
        } else {
            joined.push(' ');
            joined.push_str(&part);
        }
    }

    WHITESPACE_RUN.replace_all(&joined, " ").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_default_music_layout_and_drops_orphan_text() {
        let layout = default_music_layout();
        let mut vars = HashMap::new();
        vars.insert("title".into(), "Probablemente".into());
        vars.insert("artist".into(), "Christian Nodal".into());
        vars.insert("album".into(), "Me Dejé Llevar".into());

        assert_eq!(render_line(&layout.details, &vars), "Probablemente");
        assert_eq!(render_line(&layout.state, &vars), "by Christian Nodal");
        assert_eq!(render_line(&layout.large_text, &vars), "Me Dejé Llevar");

        // No artist -> "by" drops off cleanly.
        vars.insert("artist".into(), "".into());
        assert_eq!(render_line(&layout.state, &vars), "");
    }

    #[test]
    fn renders_video_episode_and_hides_year() {
        let layout = default_video_layout();
        let vars = video_variables(&VideoFacts {
            title: "Frieren".into(),
            season: Some(1),
            episode: Some(11),
            year: Some(2023),
        });
        assert_eq!(render_line(&layout.details, &vars), "Frieren");
        assert_eq!(render_line(&layout.state, &vars), "S1E11");

        let film_vars = video_variables(&VideoFacts {
            title: "Akira".into(),
            season: None,
            episode: None,
            year: Some(1988),
        });
        assert_eq!(render_line(&layout.state, &film_vars), "1988");
    }
}
