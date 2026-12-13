//! LRC synced-lyrics parser and disk cache helpers.

use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LyricLine {
    pub time_secs: f64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedLyrics {
    pub synced: Vec<LyricLine>,
    pub plain: String,
}

/// Parses `[mm:ss.xx]` or `[mm:ss.xxx]` LRC lines into sorted `LyricLine`s.
pub fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('[') {
            continue;
        }
        // Support multi-tag lines like [00:12.00][01:02.50]Chorus
        let mut rest = trimmed;
        let mut timestamps = Vec::new();
        while let Some(after_open) = rest.strip_prefix('[') {
            if let Some(close_idx) = after_open.find(']') {
                let tag = &after_open[..close_idx];
                if let Some(t) = parse_timestamp(tag) {
                    timestamps.push(t);
                    rest = &after_open[close_idx + 1..];
                    continue;
                }
            }
            break;
        }
        let lyric_text = rest.trim();
        for t in timestamps {
            out.push(LyricLine {
                time_secs: t,
                text: lyric_text.to_string(),
            });
        }
    }
    out.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
    out
}

fn parse_timestamp(tag: &str) -> Option<f64> {
    let (m_str, s_str) = tag.split_once(':')?;
    let mins: f64 = m_str.trim().parse().ok()?;
    let secs: f64 = s_str.trim().parse().ok()?;
    if mins >= 0.0 && secs >= 0.0 {
        Some(mins * 60.0 + secs)
    } else {
        None
    }
}

/// Returns `(current_line, next_line)` for playback position `pos_secs`.
pub fn active_lyric_pair(lines: &[LyricLine], pos_secs: f64) -> (&str, &str) {
    if lines.is_empty() {
        return ("", "");
    }
    let idx = lines.partition_point(|l| l.time_secs <= pos_secs + 0.15);
    if idx == 0 {
        ("", lines[0].text.as_str())
    } else {
        let cur = lines[idx - 1].text.as_str();
        let next = lines.get(idx).map(|l| l.text.as_str()).unwrap_or("");
        (cur, next)
    }
}

pub fn cache_key(artist: &str, title: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
            .take(48)
            .collect()
    };
    format!("{}__{}.json", clean(artist), clean(title))
}

pub fn load_cached(cache_dir: &Path, artist: &str, title: &str) -> Option<CachedLyrics> {
    let path = cache_dir.join(cache_key(artist, title));
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_cached(cache_dir: &Path, artist: &str, title: &str, data: &CachedLyrics) {
    if std::fs::create_dir_all(cache_dir).is_ok() {
        let path = cache_dir.join(cache_key(artist, title));
        if let Ok(json) = serde_json::to_string(data) {
            let _ = std::fs::write(path, json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_queries_lrc_timestamps() {
        let lrc = "[00:10.50]First line\n[00:20.00][01:00.25]Chorus\n[00:35.125]Bridge";
        let lines = parse_lrc(lrc);
        assert_eq!(lines.len(), 4);
        assert_eq!(active_lyric_pair(&lines, 12.0), ("First line", "Chorus"));
        assert_eq!(active_lyric_pair(&lines, 20.1), ("Chorus", "Bridge"));
        assert_eq!(active_lyric_pair(&lines, 61.0), ("Chorus", ""));
    }
}
