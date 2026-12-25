//! Local vocabulary & word-replacement post-processor for Ashborn voice input
//! (inspired by `anomalyco/hex`'s `.hexwords` replacements and cleanup rules).
//!
//! Reads `%LOCALAPPDATA%\Ashborn\replacements.txt` with `wrong => right` rules.
//! Runs entirely locally with zero extra crates and negligible RAM.

use std::fs;
use std::path::{Path, PathBuf};

const TEMPLATE: &str = "\
# Ashborn custom vocabulary & word replacements
# One rule per line: wrong => right
# Matching is case-insensitive and respects word boundaries.
# Optional [app] sections scope rules to a specific app (matching Hex per-app rules).
# Examples (remove '#' to enable):
# ash born => Ashborn
# gamma 4 => Gemma 4
#
# [code]
# async await => async/await
";

pub fn replacements_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("Ashborn").join("replacements.txt"))
}

/// Create the default commented template once if it does not exist yet.
pub fn ensure_replacements_file() {
    let Some(path) = replacements_path() else {
        return;
    };
    if path.exists() {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&path, TEMPLATE);
}

/// Parse global `wrong => right` (or `wrong -> right`) rules, ignoring `[app]` sections.
pub fn parse_replacements(content: &str) -> Vec<(String, String)> {
    parse_replacements_for(content, "")
}

/// Parse global rules plus any `[section]` matching `app` (case-insensitive substring),
/// sorted longest-match first.
pub fn parse_replacements_for(content: &str, app: &str) -> Vec<(String, String)> {
    let app_low = app.trim().to_ascii_lowercase();
    let mut section = String::new();
    let mut rules = Vec::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = inner.trim().to_ascii_lowercase();
            continue;
        }
        let applies = section.is_empty() || (!app_low.is_empty() && app_low.contains(&section));
        if !applies {
            continue;
        }
        let pair = line.split_once("=>").or_else(|| line.split_once("->"));
        let Some((from, to)) = pair else {
            continue;
        };
        let from = from.trim();
        let to = to.trim();
        if !from.is_empty() && !to.is_empty() {
            rules.push((from.to_string(), to.to_string()));
        }
    }
    rules.sort_by_key(|(from, _)| std::cmp::Reverse(from.chars().count()));
    rules
}

pub fn load_replacements_from(path: &Path) -> Vec<(String, String)> {
    load_replacements_for_from(path, "")
}

pub fn load_replacements_for_from(path: &Path, app: &str) -> Vec<(String, String)> {
    fs::read_to_string(path)
        .map(|s| parse_replacements_for(&s, app))
        .unwrap_or_default()
}

pub fn load_replacements() -> Vec<(String, String)> {
    replacements_path()
        .map(|p| load_replacements_from(&p))
        .unwrap_or_default()
}

pub fn load_replacements_for(app: &str) -> Vec<(String, String)> {
    replacements_path()
        .map(|p| load_replacements_for_from(&p, app))
        .unwrap_or_default()
}

#[inline]
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Case-insensitive whole-word/phrase replacement without regex dependencies.
pub fn apply_replacements(text: &str, rules: &[(String, String)]) -> String {
    if text.is_empty() || rules.is_empty() {
        return text.to_string();
    }
    let mut current = text.to_string();
    for (from, to) in rules {
        let needle: Vec<char> = from.chars().flat_map(|c| c.to_lowercase()).collect();
        if needle.is_empty() {
            continue;
        }
        let src: Vec<char> = current.chars().collect();
        let mut out = String::with_capacity(current.len());
        let mut i = 0;
        let mut changed = false;
        while i < src.len() {
            let mut j = i;
            let mut matched = true;
            let mut n_idx = 0;
            while n_idx < needle.len() {
                if j >= src.len() {
                    matched = false;
                    break;
                }
                let mut low = src[j].to_lowercase();
                for lc in &mut low {
                    if n_idx >= needle.len() || lc != needle[n_idx] {
                        matched = false;
                        break;
                    }
                    n_idx += 1;
                }
                if !matched {
                    break;
                }
                j += 1;
            }
            if matched && n_idx == needle.len() {
                let left_ok = i == 0 || !is_word_char(src[i - 1]);
                let right_ok = j == src.len() || !is_word_char(src[j]);
                if left_ok && right_ok {
                    out.push_str(to);
                    i = j;
                    changed = true;
                    continue;
                }
            }
            out.push(src[i]);
            i += 1;
        }
        if changed {
            current = out;
        }
    }
    current
}

fn is_filler_word(word: &str) -> bool {
    let bare = word
        .trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':'))
        .to_ascii_lowercase();
    matches!(bare.as_str(), "um" | "umm" | "uh" | "uhh" | "er" | "erm")
}

/// Remove conservative filler words, collapse repeated whitespace, and tighten
/// spaces before punctuation.
pub fn cleanup_transcript(raw: &str) -> String {
    let kept: Vec<&str> = raw.split_whitespace().filter(|w| !is_filler_word(w)).collect();
    if kept.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(raw.len());
    for (idx, tok) in kept.iter().enumerate() {
        let starts_punct = tok
            .chars()
            .next()
            .is_some_and(|c| matches!(c, '.' | ',' | '!' | '?' | ':' | ';'));
        if idx > 0 && !starts_punct {
            out.push(' ');
        }
        out.push_str(tok);
    }
    out
}

/// Clean filler words/spacing and apply global rules from `replacements.txt`.
pub fn process_transcript(raw: &str) -> String {
    process_transcript_for(raw, "")
}

/// Clean filler words/spacing and apply global + `[app]` rules from `replacements.txt`.
pub fn process_transcript_for(raw: &str, app: &str) -> String {
    let cleaned = cleanup_transcript(raw);
    if cleaned.is_empty() {
        return cleaned;
    }
    let rules = load_replacements_for(app);
    apply_replacements(&cleaned, &rules)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_replacements_ignores_comments_and_sorts_longest_first() {
        let rules = parse_replacements(
            "
            # comment
            ash => Ash
            ash born => Ashborn
            gamma 4 -> Gemma 4
            invalid line
            ",
        );
        assert_eq!(
            rules,
            vec![
                ("ash born".into(), "Ashborn".into()),
                ("gamma 4".into(), "Gemma 4".into()),
                ("ash".into(), "Ash".into()),
            ]
        );
    }

    #[test]
    fn apply_replacements_respects_case_and_word_boundaries() {
        let rules = vec![("ash born".into(), "Ashborn".into()), ("cat".into(), "dog".into())];
        assert_eq!(
            apply_replacements("open Ash Born and catch the cat!", &rules),
            "open Ashborn and catch the dog!"
        );
    }

    #[test]
    fn cleanup_transcript_strips_fillers_and_fixes_punctuation() {
        assert_eq!(
            cleanup_transcript("  um,  open   youtube ,  uh  please ! "),
            "open youtube, please!"
        );
        assert_eq!(cleanup_transcript("uh um"), "");
    }

    #[test]
    fn parse_replacements_for_scopes_app_sections() {
        let src = "
            ash born => Ashborn
            [code]
            async await => async/await
            [brave]
            zee news => Zee News
        ";
        let code_rules = parse_replacements_for(src, "VS Code");
        assert!(code_rules.iter().any(|(f, t)| f == "async await" && t == "async/await"));
        assert!(code_rules.iter().any(|(f, t)| f == "ash born" && t == "Ashborn"));
        assert!(!code_rules.iter().any(|(f, _)| f == "zee news"));

        let global_rules = parse_replacements(src);
        assert_eq!(global_rules, vec![("ash born".into(), "Ashborn".into())]);
    }
}
