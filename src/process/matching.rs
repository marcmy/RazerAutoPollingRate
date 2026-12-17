use crate::config::app_config::DetectionMode;
use crate::config::rules::{
    normalize_executable_path, normalize_process_name, RuleDetectionMode, RuleEntry,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub process_name: String,
    pub executable_path: Option<String>,
}

impl ProcessInfo {
    pub fn new(process_name: impl Into<String>, executable_path: Option<String>) -> Self {
        Self {
            process_name: process_name.into(),
            executable_path,
        }
    }

    pub fn normalized_name(&self) -> String {
        normalize_process_name(&self.process_name)
    }

    pub fn normalized_path(&self) -> Option<String> {
        self.executable_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_executable_path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionSource {
    Inactive,
    Configured,
    Library,
    Disabled,
}

impl SelectionSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Inactive => "inactive",
            Self::Configured => "configured",
            Self::Library => "library",
            Self::Disabled => "disabled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollingSelection {
    pub target_rate: u32,
    pub matched_process: Option<String>,
    pub matched_process_info: Option<ProcessInfo>,
    pub matched_rule: Option<RuleEntry>,
    pub matched_detection_mode: Option<DetectionMode>,
    pub source: SelectionSource,
    pub turbo_mode_ambiguous: bool,
}

#[derive(Debug, Clone)]
pub struct MatchOptions<'a> {
    pub foreground_process: Option<&'a ProcessInfo>,
    pub running_processes: &'a [ProcessInfo],
    pub default_detection_mode: DetectionMode,
    pub inactive_polling_rate: u32,
    pub default_game_polling_rate: u32,
}

pub fn get_rule_detection_mode(entry: &RuleEntry, default_mode: DetectionMode) -> DetectionMode {
    match entry.detection_mode {
        RuleDetectionMode::Foreground => DetectionMode::Foreground,
        RuleDetectionMode::Running => DetectionMode::Running,
        RuleDetectionMode::Default => default_mode,
    }
}

pub fn rule_needs_running_processes(entry: &RuleEntry, default_mode: DetectionMode) -> bool {
    get_rule_detection_mode(entry, default_mode) == DetectionMode::Running
}

pub fn resolve_entry_polling_rate(
    entry: &RuleEntry,
    default_game_polling_rate: u32,
    inactive_polling_rate: u32,
) -> u32 {
    if entry.uses_default_polling_rate {
        if default_game_polling_rate > 0 {
            default_game_polling_rate
        } else {
            inactive_polling_rate
        }
    } else {
        entry.polling_rate.unwrap_or(inactive_polling_rate)
    }
}

/// Evaluate whether a path rule can safely match a pathless process by name.
/// Returns `Some(turbo_mode_ambiguous)` when all path rules sharing `entry.process_name`
/// agree on effective polling rate AND effective detection mode.
/// Returns `None` if effective rates or detection modes conflict.
fn evaluate_path_name_fallback(
    entries: &[RuleEntry],
    entry: &RuleEntry,
    default_mode: DetectionMode,
    default_game_polling_rate: u32,
    inactive_polling_rate: u32,
) -> Option<bool> {
    let target_name = normalize_process_name(&entry.process_name);
    let expected_rate =
        resolve_entry_polling_rate(entry, default_game_polling_rate, inactive_polling_rate);
    let expected_mode = get_rule_detection_mode(entry, default_mode);
    let expected_turbo = entry.turbo_mode;

    let mut turbo_ambiguous = false;
    for other in entries {
        if other.executable_path.is_none() {
            continue;
        }
        if normalize_process_name(&other.process_name) != target_name {
            continue;
        }
        let other_rate =
            resolve_entry_polling_rate(other, default_game_polling_rate, inactive_polling_rate);
        let other_mode = get_rule_detection_mode(other, default_mode);
        if other_rate != expected_rate || other_mode != expected_mode {
            return None;
        }
        if other.turbo_mode != expected_turbo {
            turbo_ambiguous = true;
        }
    }

    Some(turbo_ambiguous)
}

fn candidates_for_mode<'a>(
    mode: DetectionMode,
    foreground: Option<&'a ProcessInfo>,
    running: &'a [ProcessInfo],
) -> Vec<&'a ProcessInfo> {
    match mode {
        DetectionMode::Running => running.iter().collect(),
        DetectionMode::Foreground => foreground.into_iter().collect(),
    }
}

/// Full 3-tier configured rule matcher (`exact-path` -> safe `path-name` -> bare `name`).
pub fn select_configured_polling_rate(
    entries: &[RuleEntry],
    opts: &MatchOptions<'_>,
) -> PollingSelection {
    // Tier 1: exact executable path match (config order wins)
    for entry in entries {
        let Some(rule_path) = entry.executable_path.as_deref() else {
            continue;
        };
        let norm_rule_path = normalize_executable_path(rule_path);
        let mode = get_rule_detection_mode(entry, opts.default_detection_mode);
        for candidate in candidates_for_mode(mode, opts.foreground_process, opts.running_processes)
        {
            if let Some(cand_path) = candidate.normalized_path() {
                if cand_path == norm_rule_path {
                    return PollingSelection {
                        target_rate: resolve_entry_polling_rate(
                            entry,
                            opts.default_game_polling_rate,
                            opts.inactive_polling_rate,
                        ),
                        matched_process: Some(entry.raw_target.clone()),
                        matched_process_info: Some(candidate.clone()),
                        matched_rule: Some(entry.clone()),
                        matched_detection_mode: Some(mode),
                        source: SelectionSource::Configured,
                        turbo_mode_ambiguous: false,
                    };
                }
            }
        }
    }

    // Tier 2: safe path-rule fallback to bare process name when Windows hides the executable path
    for entry in entries {
        if entry.executable_path.is_none() {
            continue;
        }
        let rule_name = normalize_process_name(&entry.process_name);
        let mode = get_rule_detection_mode(entry, opts.default_detection_mode);
        let candidates = candidates_for_mode(mode, opts.foreground_process, opts.running_processes);
        let matching_pathless = candidates
            .into_iter()
            .find(|cand| cand.normalized_path().is_none() && cand.normalized_name() == rule_name);
        let Some(candidate) = matching_pathless else {
            continue;
        };
        if let Some(turbo_ambiguous) = evaluate_path_name_fallback(
            entries,
            entry,
            opts.default_detection_mode,
            opts.default_game_polling_rate,
            opts.inactive_polling_rate,
        ) {
            return PollingSelection {
                target_rate: resolve_entry_polling_rate(
                    entry,
                    opts.default_game_polling_rate,
                    opts.inactive_polling_rate,
                ),
                matched_process: Some(entry.raw_target.clone()),
                matched_process_info: Some(candidate.clone()),
                matched_rule: Some(entry.clone()),
                matched_detection_mode: Some(mode),
                source: SelectionSource::Configured,
                turbo_mode_ambiguous: turbo_ambiguous,
            };
        }
    }

    // Tier 3: bare process-name rules (config order wins)
    for entry in entries {
        if entry.executable_path.is_some() {
            continue;
        }
        let rule_name = normalize_process_name(&entry.process_name);
        let mode = get_rule_detection_mode(entry, opts.default_detection_mode);
        for candidate in candidates_for_mode(mode, opts.foreground_process, opts.running_processes)
        {
            if candidate.normalized_name() == rule_name {
                return PollingSelection {
                    target_rate: resolve_entry_polling_rate(
                        entry,
                        opts.default_game_polling_rate,
                        opts.inactive_polling_rate,
                    ),
                    matched_process: Some(entry.raw_target.clone()),
                    matched_process_info: Some(candidate.clone()),
                    matched_rule: Some(entry.clone()),
                    matched_detection_mode: Some(mode),
                    source: SelectionSource::Configured,
                    turbo_mode_ambiguous: false,
                };
            }
        }
    }

    PollingSelection {
        target_rate: opts.inactive_polling_rate,
        matched_process: None,
        matched_process_info: None,
        matched_rule: None,
        matched_detection_mode: None,
        source: SelectionSource::Inactive,
        turbo_mode_ambiguous: false,
    }
}

/// Running-process selection without path-name fallback (matches `selectTargetPollingRate` in JS,
/// used by diagnostic logging session tracking and legacy running-process tests).
pub fn select_target_polling_rate(
    entries: &[RuleEntry],
    running_processes: &[ProcessInfo],
    inactive_polling_rate: u32,
    default_game_polling_rate: u32,
) -> PollingSelection {
    // Tier 1: exact path
    for entry in entries {
        let Some(rule_path) = entry.executable_path.as_deref() else {
            continue;
        };
        let norm_rule_path = normalize_executable_path(rule_path);
        for candidate in running_processes {
            if candidate.normalized_path().as_deref() == Some(norm_rule_path.as_str()) {
                return PollingSelection {
                    target_rate: resolve_entry_polling_rate(
                        entry,
                        default_game_polling_rate,
                        inactive_polling_rate,
                    ),
                    matched_process: Some(entry.raw_target.clone()),
                    matched_process_info: Some(candidate.clone()),
                    matched_rule: Some(entry.clone()),
                    matched_detection_mode: Some(DetectionMode::Running),
                    source: SelectionSource::Configured,
                    turbo_mode_ambiguous: false,
                };
            }
        }
    }

    // Tier 2: bare process name
    for entry in entries {
        if entry.executable_path.is_some() {
            continue;
        }
        let rule_name = normalize_process_name(&entry.process_name);
        for candidate in running_processes {
            if candidate.normalized_name() == rule_name {
                return PollingSelection {
                    target_rate: resolve_entry_polling_rate(
                        entry,
                        default_game_polling_rate,
                        inactive_polling_rate,
                    ),
                    matched_process: Some(entry.raw_target.clone()),
                    matched_process_info: Some(candidate.clone()),
                    matched_rule: Some(entry.clone()),
                    matched_detection_mode: Some(DetectionMode::Running),
                    source: SelectionSource::Configured,
                    turbo_mode_ambiguous: false,
                };
            }
        }
    }

    PollingSelection {
        target_rate: inactive_polling_rate,
        matched_process: None,
        matched_process_info: None,
        matched_rule: None,
        matched_detection_mode: None,
        source: SelectionSource::Inactive,
        turbo_mode_ambiguous: false,
    }
}

pub fn select_foreground_polling_rate(
    entries: &[RuleEntry],
    foreground_process: Option<&ProcessInfo>,
    inactive_polling_rate: u32,
    default_game_polling_rate: u32,
) -> PollingSelection {
    select_configured_polling_rate(
        entries,
        &MatchOptions {
            foreground_process,
            running_processes: &[],
            default_detection_mode: DetectionMode::Foreground,
            inactive_polling_rate,
            default_game_polling_rate,
        },
    )
}
