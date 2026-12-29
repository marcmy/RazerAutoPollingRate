use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::persistence::{backup_path, read_with_backup, seed_backup, write_with_backup};

use crate::config::game_metadata::{normalize_game_metadata, GameMetadataEntry};
use crate::config::rates::parse_polling_rate;
use crate::config::rules::{parse_process_config, serialize_rule_entry, RuleEntry};

pub const MIN_POLLING_CHECK_INTERVAL_MS: u64 = 200;
pub const MAX_POLLING_CHECK_INTERVAL_MS: u64 = 60_000;
pub const DEFAULT_POLLING_CHECK_INTERVAL_MS: u64 = 1500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DetectionMode {
    #[default]
    Foreground,
    Running,
}

impl DetectionMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Foreground => "foreground",
            Self::Running => "running",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Foreground => "foreground window",
            Self::Running => "running processes",
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    pub inactive_polling_rate: u32,
    pub default_game_polling_rate: u32,
    pub detection_mode: DetectionMode,
    pub auto_detect_games: bool,
    pub autostart: bool,
    pub automatic_update_checks: bool,
    #[serde(default = "default_true")]
    pub background_battery_polling: bool,
    /// Lets the app switch off the onboard profile of a Logitech mouse that refuses a rate.
    #[serde(default)]
    pub override_onboard_profile: bool,
    pub diagnostic_logging: bool,
    pub verbose_diagnostic_logging: bool,
    pub polling_check_interval_ms: u64,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            inactive_polling_rate: 500,
            default_game_polling_rate: 1000,
            detection_mode: DetectionMode::Foreground,
            auto_detect_games: true,
            autostart: true,
            automatic_update_checks: true,
            background_battery_polling: true,
            override_onboard_profile: false,
            diagnostic_logging: false,
            verbose_diagnostic_logging: false,
            polling_check_interval_ms: DEFAULT_POLLING_CHECK_INTERVAL_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppConfig {
    pub settings: AppSettings,
    pub entries: Vec<RuleEntry>,
    pub game_folders: Vec<String>,
    pub game_metadata: Vec<GameMetadataEntry>,
    pub warnings: Vec<String>,
}

pub fn normalize_polling_check_interval_ms(value: &str) -> u64 {
    let trimmed = value.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return DEFAULT_POLLING_CHECK_INTERVAL_MS;
    }
    match trimmed.parse::<u64>() {
        Ok(n) if (MIN_POLLING_CHECK_INTERVAL_MS..=MAX_POLLING_CHECK_INTERVAL_MS).contains(&n) => n,
        _ => DEFAULT_POLLING_CHECK_INTERVAL_MS,
    }
}

pub fn clamp_polling_check_interval_ms(value: u64) -> u64 {
    if (MIN_POLLING_CHECK_INTERVAL_MS..=MAX_POLLING_CHECK_INTERVAL_MS).contains(&value) {
        value
    } else {
        DEFAULT_POLLING_CHECK_INTERVAL_MS
    }
}

fn parse_bool(value: Option<&String>, default: bool) -> bool {
    let Some(raw) = value else {
        return default;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => true,
        "false" | "0" | "no" | "off" => false,
        _ => default,
    }
}

pub fn parse_ini(content: &str) -> HashMap<String, HashMap<String, String>> {
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current_section: Option<String> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') && line.len() >= 3 {
            let name = line[1..line.len() - 1].trim().to_ascii_lowercase();
            current_section = Some(name.clone());
            sections.entry(name).or_default();
            continue;
        }
        let Some(section_name) = &current_section else {
            continue;
        };
        let Some(eq_pos) = line.find('=') else {
            continue;
        };
        let key = line[..eq_pos].trim().to_ascii_lowercase();
        let value = line[eq_pos + 1..].trim().to_string();
        if !key.is_empty() {
            sections
                .entry(section_name.clone())
                .or_default()
                .insert(key, value);
        }
    }

    sections
}

fn parse_list_section(section: Option<&HashMap<String, String>>) -> Vec<String> {
    let Some(map) = section else {
        return Vec::new();
    };
    let mut numbered: Vec<(u64, &String)> = map
        .iter()
        .filter_map(|(k, v)| {
            if !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()) {
                k.parse::<u64>().ok().map(|n| (n, v))
            } else {
                None
            }
        })
        .collect();
    numbered.sort_by_key(|(n, _)| *n);
    numbered
        .into_iter()
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect()
}

pub fn parse_app_config(content: &str) -> AppConfig {
    let sections = parse_ini(content);
    let defaults = AppSettings::default();
    let settings_map = sections.get("settings");

    let inactive_polling_rate = settings_map
        .and_then(|m| m.get("inactive_polling_rate"))
        .and_then(|v| parse_polling_rate(v))
        .filter(|&r| r <= 1000)
        .unwrap_or(defaults.inactive_polling_rate);

    let default_game_polling_rate = settings_map
        .and_then(|m| m.get("default_game_polling_rate"))
        .and_then(|v| parse_polling_rate(v))
        .unwrap_or(defaults.default_game_polling_rate);

    let detection_mode = match settings_map
        .and_then(|m| m.get("detection_mode"))
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("running") => DetectionMode::Running,
        _ => DetectionMode::Foreground,
    };

    let auto_detect_games = parse_bool(
        settings_map.and_then(|m| m.get("auto_detect_games")),
        defaults.auto_detect_games,
    );
    let autostart = parse_bool(
        settings_map.and_then(|m| m.get("autostart")),
        defaults.autostart,
    );
    let automatic_update_checks = parse_bool(
        settings_map.and_then(|m| m.get("auto_check_updates")),
        defaults.automatic_update_checks,
    );
    let background_battery_polling = parse_bool(
        settings_map.and_then(|m| m.get("background_battery_polling")),
        defaults.background_battery_polling,
    );
    let override_onboard_profile = parse_bool(
        settings_map.and_then(|m| m.get("override_onboard_profile")),
        defaults.override_onboard_profile,
    );
    let diagnostic_logging = parse_bool(
        settings_map.and_then(|m| m.get("diagnostic_logging")),
        defaults.diagnostic_logging,
    );
    let verbose_diagnostic_logging = parse_bool(
        settings_map.and_then(|m| m.get("verbose_diagnostic_logging")),
        defaults.verbose_diagnostic_logging,
    );
    let polling_check_interval_ms = settings_map
        .and_then(|m| m.get("polling_check_interval_ms"))
        .map(|v| normalize_polling_check_interval_ms(v))
        .unwrap_or(defaults.polling_check_interval_ms);

    let settings = AppSettings {
        inactive_polling_rate,
        default_game_polling_rate,
        detection_mode,
        auto_detect_games,
        autostart,
        automatic_update_checks,
        background_battery_polling,
        override_onboard_profile,
        diagnostic_logging,
        verbose_diagnostic_logging,
        polling_check_interval_ms,
    };

    let game_folders = parse_list_section(sections.get("game_folders"));

    let raw_metadata: Vec<GameMetadataEntry> = parse_list_section(sections.get("game_metadata"))
        .into_iter()
        .filter_map(|line| serde_json::from_str::<GameMetadataEntry>(&line).ok())
        .collect();
    let game_metadata = normalize_game_metadata(&raw_metadata);

    let rule_lines = parse_list_section(sections.get("rules"));
    let parsed_rules = parse_process_config(&rule_lines.join("\n"));

    AppConfig {
        settings,
        entries: parsed_rules.entries,
        game_folders,
        game_metadata,
        warnings: parsed_rules.warnings,
    }
}

pub fn serialize_app_config(
    settings: &AppSettings,
    entries: &[RuleEntry],
    game_folders: &[String],
    game_metadata: &[GameMetadataEntry],
) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push("[settings]".to_string());
    lines.push(format!(
        "inactive_polling_rate={}",
        settings.inactive_polling_rate
    ));
    lines.push(format!(
        "default_game_polling_rate={}",
        settings.default_game_polling_rate
    ));
    lines.push(format!(
        "detection_mode={}",
        settings.detection_mode.as_str()
    ));
    lines.push(format!("auto_detect_games={}", settings.auto_detect_games));
    lines.push(format!("autostart={}", settings.autostart));
    lines.push(format!(
        "auto_check_updates={}",
        settings.automatic_update_checks
    ));
    lines.push(format!(
        "background_battery_polling={}",
        settings.background_battery_polling
    ));
    lines.push(format!(
        "override_onboard_profile={}",
        settings.override_onboard_profile
    ));
    lines.push(format!(
        "diagnostic_logging={}",
        settings.diagnostic_logging
    ));
    lines.push(format!(
        "verbose_diagnostic_logging={}",
        settings.verbose_diagnostic_logging
    ));
    lines.push("# Debug only: default 1500 ms; accepted range 200-60000 ms.".to_string());
    lines.push(format!(
        "polling_check_interval_ms={}",
        clamp_polling_check_interval_ms(settings.polling_check_interval_ms)
    ));

    lines.push(String::new());
    lines.push("[game_folders]".to_string());
    let mut folder_idx = 1usize;
    for folder in game_folders {
        let trimmed = folder.trim();
        if !trimmed.is_empty() {
            lines.push(format!("{folder_idx}={trimmed}"));
            folder_idx += 1;
        }
    }

    lines.push(String::new());
    lines.push("[game_metadata]".to_string());
    let normalized_meta = normalize_game_metadata(game_metadata);
    for (idx, item) in normalized_meta.iter().enumerate() {
        if let Ok(json) = serde_json::to_string(item) {
            lines.push(format!("{}={json}", idx + 1));
        }
    }

    lines.push(String::new());
    lines.push("[rules]".to_string());
    for (idx, entry) in entries.iter().enumerate() {
        lines.push(format!("{}={}", idx + 1, serialize_rule_entry(entry)));
    }

    let mut out = lines.join("\n");
    out.push('\n');
    out
}

pub fn ensure_config_backup(path: &Path) -> io::Result<()> {
    seed_backup(path, valid_ini)
}

pub(crate) fn config_backup_path(path: &Path) -> std::path::PathBuf {
    backup_path(path)
}

pub fn config_exists(path: &Path) -> bool {
    path.is_file() || config_backup_path(path).is_file()
}

/// Identify obvious corruption without requiring newer settings or rejecting
/// partial, older/manual INI files with recognized sections.
fn valid_ini(bytes: &[u8]) -> bool {
    let Ok(content) = std::str::from_utf8(bytes) else {
        return false;
    };
    if content.contains('\0') {
        return false;
    }
    let sections = parse_ini(content);
    ["settings", "game_folders", "game_metadata", "rules"]
        .iter()
        .any(|section| {
            sections
                .get(*section)
                .is_some_and(|entries| !entries.is_empty())
        })
}

fn read_valid_ini(path: &Path) -> io::Result<Option<AppConfig>> {
    match fs::read(path) {
        Ok(bytes) if valid_ini(&bytes) => {
            let content = std::str::from_utf8(&bytes).expect("validated UTF-8");
            Ok(Some(parse_app_config(content)))
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid settings file at {}", path.display()),
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Startup must not silently substitute default polling rates for corrupt
/// settings when neither the primary nor a backup can be read.
pub fn try_read_app_config(path: &Path) -> io::Result<AppConfig> {
    let (config, recovered) = read_with_backup(path, read_valid_ini)?;
    let mut config = config.unwrap_or_default();
    if recovered {
        config.warnings.push(format!(
            "Recovered settings from backup at {}",
            backup_path(path).display()
        ));
    }
    Ok(config)
}

pub fn read_app_config(path: &Path) -> AppConfig {
    try_read_app_config(path).unwrap_or_else(|err| AppConfig {
        warnings: vec![format!("Unable to read settings: {err}")],
        ..AppConfig::default()
    })
}

pub fn write_app_config(
    path: &Path,
    settings: &AppSettings,
    entries: &[RuleEntry],
    game_folders: &[String],
    game_metadata: &[GameMetadataEntry],
) -> io::Result<()> {
    let serialized = serialize_app_config(settings, entries, game_folders, game_metadata);
    write_with_backup(path, serialized.as_bytes(), valid_ini)
}
