use std::collections::HashSet;

use crate::updater::version::parse_rolling_version;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangelogItem {
    pub heading: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    pub sha: String,
    pub subject: String,
}

pub fn extract_unreleased_items(markdown: &str) -> Vec<ChangelogItem> {
    let lines: Vec<&str> = markdown.lines().collect();
    let Some(start) = lines.iter().position(|line| {
        let trimmed = line.trim();
        trimmed.len() >= 13
            && trimmed.starts_with("##")
            && trimmed[2..].trim().eq_ignore_ascii_case("unreleased")
    }) else {
        return Vec::new();
    };

    let mut items = Vec::new();
    let mut heading: Option<String> = None;

    for &line in &lines[start + 1..] {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") || trimmed == "##" {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("### ") {
            let h = rest.trim();
            if !h.is_empty() {
                heading = Some(h.to_string());
            }
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let body = rest.trim();
            if !body.is_empty() {
                items.push(ChangelogItem {
                    heading: heading.clone(),
                    text: format!("- {body}"),
                });
            }
        }
    }

    items
}

pub fn new_unreleased_items(
    current_changelog: &str,
    previous_changelog: &str,
) -> Vec<ChangelogItem> {
    let previous: HashSet<String> = extract_unreleased_items(previous_changelog)
        .into_iter()
        .map(|item| format!("{}\0{}", item.heading.as_deref().unwrap_or(""), item.text))
        .collect();

    extract_unreleased_items(current_changelog)
        .into_iter()
        .filter(|item| {
            let key = format!("{}\0{}", item.heading.as_deref().unwrap_or(""), item.text);
            !previous.contains(&key)
        })
        .collect()
}

pub fn format_changelog_items(items: &[ChangelogItem]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current_heading: Option<Option<&str>> = None;

    for item in items {
        let heading = item.heading.as_deref();
        if current_heading != Some(heading) {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            if let Some(h) = heading {
                lines.push(format!("### {h}"));
                lines.push(String::new());
            }
            current_heading = Some(heading);
        }
        lines.push(item.text.clone());
    }
    lines
}

pub fn is_housekeeping_subject(subject: &str) -> bool {
    let trimmed = subject.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ci:")
        || lower.starts_with("docs:")
        || lower.starts_with("test:")
        || lower.starts_with("build:")
    {
        return true;
    }
    if let Some(after_build) = lower.strip_prefix("build(") {
        if let Some(close) = after_build.find("):") {
            let rest = &after_build[close + 2..];
            return rest.starts_with(' ');
        }
    }
    false
}

pub fn humanize_commit_subject(subject: &str) -> String {
    let trimmed = subject.trim();
    let lower = trimmed.to_ascii_lowercase();
    let prefixes = ["feat", "fix", "perf", "refactor"];
    let mut cleaned = trimmed;

    for prefix in prefixes {
        if lower.starts_with(prefix) {
            let after = &trimmed[prefix.len()..];
            if let Some(rest) = after.strip_prefix(':') {
                cleaned = rest.trim_start();
                break;
            }
            if let Some(after_paren) = after.strip_prefix('(') {
                if let Some(close) = after_paren.find("):") {
                    cleaned = after_paren[close + 2..].trim_start();
                    break;
                }
            }
        }
    }

    let mut chars = cleaned.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
    }
}

pub fn meaningful_commit_items(commits: &[CommitInfo]) -> Vec<String> {
    let candidates: Vec<&CommitInfo> = commits
        .iter()
        .filter(|c| {
            let subj = c.subject.trim();
            !subj.is_empty()
                && !is_housekeeping_subject(subj)
                && !subj.to_ascii_lowercase().starts_with("merge pull request")
        })
        .collect();

    let selected: Vec<&CommitInfo> = if !candidates.is_empty() {
        candidates
    } else {
        commits
            .iter()
            .filter(|c| !c.subject.trim().is_empty())
            .collect()
    };

    selected
        .into_iter()
        .map(|c| humanize_commit_subject(&c.subject))
        .filter(|s| !s.is_empty())
        .collect()
}

pub struct RollingReleaseNotesInput<'a> {
    pub current_version: &'a str,
    pub current_sha: &'a str,
    pub previous_tag: Option<&'a str>,
    pub repository: &'a str,
    pub current_changelog: &'a str,
    pub previous_changelog: &'a str,
    pub commits: &'a [CommitInfo],
}

pub fn build_rolling_release_notes(input: &RollingReleaseNotesInput<'_>) -> String {
    let mut lines = vec!["## What's Changed".to_string(), String::new()];
    let changelog_items = new_unreleased_items(input.current_changelog, input.previous_changelog);

    if !changelog_items.is_empty() {
        lines.extend(format_changelog_items(&changelog_items));
    } else {
        let commit_items = meaningful_commit_items(input.commits);
        if !commit_items.is_empty() {
            for item in commit_items {
                lines.push(format!("- {item}"));
            }
        } else {
            let short_sha: String = input.current_sha.chars().take(12).collect();
            let display_sha = if short_sha.is_empty() {
                "unknown"
            } else {
                &short_sha
            };
            lines.push(format!("- Changes from commit {display_sha}."));
        }
    }

    if !input.repository.is_empty()
        && !input.current_version.is_empty()
        && input.previous_tag.map(|t| !t.is_empty()).unwrap_or(false)
    {
        let prev = input.previous_tag.unwrap();
        lines.push(String::new());
        lines.push(format!(
            "**Full Changelog**: https://github.com/{}/compare/{prev}...{}",
            input.repository, input.current_version
        ));
    }

    let mut out = lines.join("\n").trim().to_string();
    out.push('\n');
    out
}

pub fn select_previous_release_tag(tags: &[String], current_version: &str) -> Option<String> {
    let mut rolling: Vec<&String> = tags
        .iter()
        .filter(|t| parse_rolling_version(t).is_some() && t.as_str() != current_version)
        .collect();
    rolling.sort_by(|a, b| b.cmp(a));
    if let Some(tag) = rolling.first() {
        return Some((*tag).clone());
    }

    let mut stable: Vec<&String> = tags
        .iter()
        .filter(|t| {
            let bytes = t.as_bytes();
            bytes.len() >= 2 && (bytes[0] == b'v' || bytes[0] == b'V') && bytes[1].is_ascii_digit()
        })
        .collect();
    stable.sort_by(|a, b| b.cmp(a));
    stable.first().map(|t| (*t).clone())
}
