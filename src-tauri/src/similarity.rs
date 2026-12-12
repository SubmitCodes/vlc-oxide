use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

/// Lowercases, folds diacritics onto base letters, folds stroke/ligature Latin
/// letters (`ß`, `ø`, `æ`, `œ`, `đ`, `ł`), and collapses non-alphanumeric runs
/// into single spaces.
pub fn normalize(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for ch in text.to_lowercase().nfd() {
        // Strip Unicode combining nonspacing marks (Mn).
        if unicode_normalization::char::canonical_combining_class(ch) != 0 {
            continue;
        }
        match ch {
            'ß' => folded.push_str("ss"),
            'ø' => folded.push('o'),
            'æ' => folded.push_str("ae"),
            'œ' => folded.push_str("oe"),
            'đ' => folded.push('d'),
            'ł' => folded.push('l'),
            c if c.is_ascii_alphanumeric() => folded.push(c),
            _ => folded.push(' '),
        }
    }

    let mut out = String::with_capacity(folded.len());
    let mut prev_space = true;
    for ch in folded.chars() {
        if ch == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn bigrams(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 2 {
        return vec![text.to_string()];
    }
    let mut grams = Vec::with_capacity(chars.len() - 1);
    for w in chars.windows(2) {
        let mut s = String::with_capacity(2);
        s.push(w[0]);
        s.push(w[1]);
        grams.push(s);
    }
    grams
}

/// Sorensen-Dice coefficient over character bigrams.
/// Returns 0.0 if either string is empty (preventing false matches on non-Latin titles).
pub fn dice_similarity(a: &str, b: &str) -> f64 {
    let grams_a = bigrams(a);
    let grams_b = bigrams(b);
    if grams_a.is_empty() || grams_b.is_empty() {
        return 0.0;
    }

    let mut counts: HashMap<&str, usize> = HashMap::with_capacity(grams_a.len());
    for g in &grams_a {
        *counts.entry(g.as_str()).or_insert(0) += 1;
    }

    let mut matches = 0usize;
    for g in &grams_b {
        if let Some(rem) = counts.get_mut(g.as_str()) {
            if *rem > 0 {
                matches += 1;
                *rem -= 1;
            }
        }
    }

    (2.0 * matches as f64) / ((grams_a.len() + grams_b.len()) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_accents_and_ligatures() {
        assert_eq!(normalize("Steins;Gate"), "steins gate");
        assert_eq!(normalize("Me Dejé Llevar"), "me deje llevar");
        assert_eq!(normalize("Corazón"), "corazon");
        assert_eq!(normalize("Björk"), "bjork");
        assert_eq!(normalize("Blue Øyster Cult"), "blue oyster cult");
        assert_eq!(normalize("Straße"), "strasse");
        assert_eq!(normalize("Cœur de Pirate"), "coeur de pirate");
    }

    #[test]
    fn dice_scores_empty_as_zero() {
        assert_eq!(dice_similarity("", ""), 0.0);
        assert_eq!(dice_similarity("", "hello"), 0.0);
        assert_eq!(dice_similarity("steins gate", "steins gate"), 1.0);
        assert!(dice_similarity("steins gate", "cowboy bebop") < 0.3);
    }
}
