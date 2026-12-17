use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::config::rules::{
    is_full_executable_path, normalize_executable_path, normalize_process_name, RuleEntry,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameMetadataEntry {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

pub fn normalize_windows_path(value: &str) -> String {
    let mut replaced = value.trim().replace('/', "\\");
    // Collapse duplicate backslashes (except leading UNC \\)
    let is_unc = replaced.starts_with("\\\\");
    let mut collapsed = String::with_capacity(replaced.len());
    let mut prev_slash = false;
    for (idx, ch) in replaced.chars().enumerate() {
        if ch == '\\' {
            if (is_unc && idx < 2) || !prev_slash {
                collapsed.push(ch);
            }
            prev_slash = true;
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }
    replaced = collapsed;
    // Strip trailing backslash unless drive root like "c:\"
    while replaced.len() > 3 && replaced.ends_with('\\') {
        replaced.pop();
    }
    replaced.to_ascii_lowercase()
}

pub fn is_path_inside_root(candidate_path: &str, root_path: &str) -> bool {
    let candidate = normalize_windows_path(candidate_path);
    let root = normalize_windows_path(root_path);
    if candidate.is_empty() || root.is_empty() {
        return false;
    }
    if candidate == root {
        return true;
    }
    let prefix = if root.ends_with('\\') {
        root
    } else {
        format!("{root}\\")
    };
    candidate.starts_with(&prefix)
}

pub fn normalize_metadata_id(id: &str) -> String {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("manual:") {
        let rest = trimmed[7..].trim();
        let normalized = if is_full_executable_path(rest) {
            normalize_executable_path(rest)
        } else {
            normalize_process_name(rest)
        };
        format!("manual:{normalized}")
    } else {
        normalize_windows_path(trimmed)
    }
}

pub fn normalize_game_metadata(items: &[GameMetadataEntry]) -> Vec<GameMetadataEntry> {
    let mut order: Vec<String> = Vec::new();
    let mut by_id: HashMap<String, GameMetadataEntry> = HashMap::new();

    for item in items {
        let id = normalize_metadata_id(&item.id);
        if id.is_empty() {
            continue;
        }
        let name = item
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let hidden = if item.hidden == Some(true) {
            Some(true)
        } else {
            None
        };
        if name.is_none() && hidden.is_none() {
            continue;
        }
        let target = item
            .target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|t| {
                if is_full_executable_path(t) {
                    normalize_executable_path(t)
                } else {
                    normalize_process_name(t)
                }
            });

        if !by_id.contains_key(&id) {
            order.push(id.clone());
        }
        by_id.insert(
            id.clone(),
            GameMetadataEntry {
                id,
                name,
                hidden,
                target,
            },
        );
    }

    order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect()
}

pub fn metadata_for_game<'a>(
    game_id: Option<&str>,
    game_root: Option<&str>,
    metadata: &'a [GameMetadataEntry],
) -> Option<&'a GameMetadataEntry> {
    let lookup_id = game_id.map(normalize_metadata_id).filter(|s| !s.is_empty());
    let lookup_root = game_root
        .map(normalize_windows_path)
        .filter(|s| !s.is_empty());

    metadata.iter().find(|entry| {
        let entry_id = normalize_metadata_id(&entry.id);
        lookup_id.as_deref() == Some(entry_id.as_str())
            || lookup_root.as_deref() == Some(entry_id.as_str())
    })
}

pub fn is_game_hidden(
    game_id: Option<&str>,
    game_root: Option<&str>,
    executable_path: Option<&str>,
    metadata: &[GameMetadataEntry],
) -> bool {
    if let Some(entry) = metadata_for_game(game_id, game_root, metadata) {
        if entry.hidden == Some(true) {
            return true;
        }
    }
    if let Some(exe) = executable_path {
        let norm_exe = normalize_executable_path(exe);
        for entry in metadata {
            if entry.hidden != Some(true) {
                continue;
            }
            if let Some(target) = &entry.target {
                if is_full_executable_path(target) && normalize_executable_path(target) == norm_exe
                {
                    return true;
                }
            }
            if !entry.id.starts_with("manual:") && is_path_inside_root(&norm_exe, &entry.id) {
                return true;
            }
        }
    }
    false
}

pub fn is_rule_hidden(entry: &RuleEntry, metadata: &[GameMetadataEntry]) -> bool {
    let raw_target_norm = if is_full_executable_path(&entry.raw_target) {
        normalize_executable_path(&entry.raw_target)
    } else {
        normalize_process_name(&entry.raw_target)
    };
    let manual_id = format!("manual:{raw_target_norm}");
    let proc_manual_id = format!("manual:{}", normalize_process_name(&entry.process_name));

    for item in metadata {
        if item.hidden != Some(true) {
            continue;
        }
        let item_id = normalize_metadata_id(&item.id);
        if item_id == manual_id || item_id == proc_manual_id {
            return true;
        }
        if let Some(target) = &item.target {
            let norm_target = if is_full_executable_path(target) {
                normalize_executable_path(target)
            } else {
                normalize_process_name(target)
            };
            if norm_target == raw_target_norm {
                return true;
            }
        }
        if let Some(exe_path) = &entry.executable_path {
            if !item_id.starts_with("manual:") && is_path_inside_root(exe_path, &item_id) {
                return true;
            }
        }
    }

    false
}
