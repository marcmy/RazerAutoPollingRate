use std::collections::HashSet;

use jiff::{civil::DateTime, tz::TimeZone};
use serde::{Deserialize, Serialize};

use crate::process::matching::SelectionSource;

pub const UPDATE_CHECK_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;
pub const DEFAULT_EMPTY_NOTES: &str = "No release notes were provided for this version.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollingVersion {
    pub value: String,
    pub year: u32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub timestamp_ms: i64,
}

pub fn parse_rolling_version(raw: &str) -> Option<RollingVersion> {
    let trimmed = raw.trim();
    if trimmed.len() != 13 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes[8] != b'.' {
        return None;
    }
    if !bytes[..8].iter().all(|b| b.is_ascii_digit())
        || !bytes[9..].iter().all(|b| b.is_ascii_digit())
    {
        return None;
    }

    let year: u32 = trimmed[0..4].parse().ok()?;
    let month: u32 = trimmed[4..6].parse().ok()?;
    let day: u32 = trimmed[6..8].parse().ok()?;
    let hour: u32 = trimmed[9..11].parse().ok()?;
    let minute: u32 = trimmed[11..13].parse().ok()?;

    let dt = DateTime::new(
        year as i16,
        month as i8,
        day as i8,
        hour as i8,
        minute as i8,
        0,
        0,
    )
    .ok()?;
    let timestamp_ms = dt
        .to_zoned_datetime(TimeZone::UTC)
        .ok()?
        .timestamp()
        .as_millisecond();

    Some(RollingVersion {
        value: trimmed.to_string(),
        year,
        month,
        day,
        hour,
        minute,
        timestamp_ms,
    })
}

/// Maps CalVer `YYYYMMDD.HHMM` to a monotonic 3-part SemVer/Windows version `YYYY.MMDD.HHMM`
/// with no leading zeros (e.g. `20260914.0818` -> `2026.914.818`).
pub fn to_internal_version(display_version: &str) -> Result<String, String> {
    let parsed = parse_rolling_version(display_version)
        .ok_or_else(|| format!("Invalid rolling version: {display_version}"))?;
    let month_day = parsed.month * 100 + parsed.day;
    let hour_minute = parsed.hour * 100 + parsed.minute;
    Ok(format!("{}.{}.{}", parsed.year, month_day, hour_minute))
}

pub fn get_display_version(build_display_version: Option<&str>, fallback_version: &str) -> String {
    if let Some(raw) = build_display_version {
        if let Some(parsed) = parse_rolling_version(raw) {
            return parsed.value;
        }
    }
    fallback_version.to_string()
}

pub fn current_app_display_version() -> String {
    get_display_version(
        option_env!("RAPR_DISPLAY_VERSION").filter(|s| !s.is_empty()),
        env!("CARGO_PKG_VERSION"),
    )
}

pub fn is_newer_rolling_version(latest_version: &str, current_version: &str) -> bool {
    let Some(latest) = parse_rolling_version(latest_version) else {
        return false;
    };
    match parse_rolling_version(current_version) {
        None => true, // Legacy SemVer builds upgrade to rolling CalVer
        Some(current) => latest.timestamp_ms > current.timestamp_ms,
    }
}

pub fn should_check_for_updates(last_checked_at_ms: Option<i64>, now_ms: i64) -> bool {
    let Some(last) = last_checked_at_ms else {
        return true;
    };
    if last <= 0 {
        return true;
    }
    now_ms - last >= UPDATE_CHECK_INTERVAL_MS
}

pub fn is_game_active(source: SelectionSource) -> bool {
    !matches!(
        source,
        SelectionSource::Inactive | SelectionSource::Disabled
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag_name: String,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

impl ReleaseInfo {
    pub fn compact(&self) -> Self {
        Self {
            tag_name: self.tag_name.clone(),
            html_url: self.html_url.clone(),
            body: Some(self.body.clone().unwrap_or_default()),
            assets: self.assets.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingChangelog {
    pub tag_name: String,
    #[serde(default)]
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangelogEntry {
    pub version: String,
    pub notes: String,
}

pub fn select_setup_asset(release: &ReleaseInfo) -> Option<&ReleaseAsset> {
    let parsed = parse_rolling_version(&release.tag_name)?;
    let expected = format!("RazerAutoPollingRate-{}.Setup.exe", parsed.value);
    release.assets.iter().find(|a| a.name == expected)
}

/// Selects the portable/in-place package asset for a rolling release:
/// prefers the native Rust `RazerAutoPollingRate-<VER>-win64-portable.zip`,
/// and falls back to the legacy Squirrel `razerautopollingrate-<internal>-full.nupkg`.
pub fn select_full_package_asset(release: &ReleaseInfo) -> Option<&ReleaseAsset> {
    let parsed = parse_rolling_version(&release.tag_name)?;
    let portable_name = format!("RazerAutoPollingRate-{}-win64-portable.zip", parsed.value);
    if let Some(asset) = release.assets.iter().find(|a| a.name == portable_name) {
        return Some(asset);
    }
    let internal = to_internal_version(&parsed.value).ok()?;
    let nupkg_name = format!("razerautopollingrate-{internal}-full.nupkg");
    release.assets.iter().find(|a| a.name == nupkg_name)
}

fn contains_scoop_word(line: &str) -> bool {
    line.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w == "scoop")
}

fn heading_level(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
        Some((hashes, trimmed[hashes + 1..].trim()))
    } else {
        None
    }
}

pub fn sanitize_release_notes(markdown: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut skipping_level: Option<usize> = None;

    for raw_line in markdown.lines() {
        let line = raw_line.trim_end();
        if let Some((lvl, title)) = heading_level(line) {
            if let Some(skip_lvl) = skipping_level {
                if lvl <= skip_lvl {
                    skipping_level = None;
                } else {
                    continue;
                }
            }
            if contains_scoop_word(title) {
                skipping_level = Some(lvl);
                continue;
            }
        } else if skipping_level.is_some() {
            continue;
        }

        if contains_scoop_word(line) {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.contains("full changelog:") || lower.contains("**full changelog**:") {
            continue;
        }

        out.push(line);
    }

    // Collapse runs of 3+ empty lines
    let mut collapsed: Vec<&str> = Vec::new();
    let mut empty_run = 0usize;
    for line in out {
        if line.trim().is_empty() {
            empty_run += 1;
            if empty_run <= 1 && !collapsed.is_empty() {
                collapsed.push("");
            }
        } else {
            empty_run = 0;
            collapsed.push(line);
        }
    }
    while collapsed
        .last()
        .map(|l| l.trim().is_empty())
        .unwrap_or(false)
    {
        collapsed.pop();
    }
    collapsed.join("\n")
}

fn strip_markdown_links(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            if let Some(close_bracket) = chars[i + 1..].iter().position(|&c| c == ']') {
                let close_b = i + 1 + close_bracket;
                if close_b + 1 < chars.len() && chars[close_b + 1] == '(' {
                    if let Some(close_paren) = chars[close_b + 2..].iter().position(|&c| c == ')') {
                        for &ch in &chars[i + 1..close_b] {
                            out.push(ch);
                        }
                        i = close_b + 2 + close_paren + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

pub fn release_notes_to_plain_text(markdown: &str) -> String {
    let sanitized = sanitize_release_notes(markdown);
    let mut lines: Vec<String> = Vec::new();
    for raw_line in sanitized.lines() {
        let stripped_heading = if let Some((_, title)) = heading_level(raw_line) {
            title.to_string()
        } else {
            raw_line.to_string()
        };
        let no_links = strip_markdown_links(&stripped_heading);
        let cleaned = no_links
            .replace("**", "")
            .replace("__", "")
            .replace('`', "");
        lines.push(cleaned);
    }
    let joined = lines.join("\n").trim().to_string();
    if joined.is_empty() {
        DEFAULT_EMPTY_NOTES.to_string()
    } else {
        joined
    }
}

pub fn should_show_installed_changelog(
    pending: Option<&PendingChangelog>,
    current_display_version: &str,
) -> bool {
    match pending {
        Some(p) => !p.tag_name.is_empty() && p.tag_name == current_display_version,
        None => false,
    }
}

pub fn build_recent_changelog_entries(
    recent_releases: &[ReleaseInfo],
    pending: Option<&PendingChangelog>,
    max_entries: usize,
) -> Vec<ChangelogEntry> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();

    if let Some(p) = pending {
        if !p.tag_name.trim().is_empty() && seen.insert(p.tag_name.clone()) {
            result.push(ChangelogEntry {
                version: p.tag_name.clone(),
                notes: release_notes_to_plain_text(&p.body),
            });
        }
    }

    for rel in recent_releases {
        if result.len() >= max_entries {
            break;
        }
        if rel.tag_name.trim().is_empty() || !seen.insert(rel.tag_name.clone()) {
            continue;
        }
        result.push(ChangelogEntry {
            version: rel.tag_name.clone(),
            notes: release_notes_to_plain_text(rel.body.as_deref().unwrap_or("")),
        });
    }

    result
}
