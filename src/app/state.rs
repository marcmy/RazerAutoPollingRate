use std::collections::HashSet;

use crate::config::app_config::{AppSettings, DetectionMode};
use crate::config::game_metadata::{
    is_path_inside_root, metadata_for_game, normalize_game_metadata, normalize_metadata_id,
    GameMetadataEntry,
};
use crate::config::rules::{
    format_rule_target, is_full_executable_path, normalize_executable_path, normalize_process_name,
    parse_process_config, win32_basename, RuleDetectionMode, RuleEntry,
};
use crate::games::activity::{
    get_game_activity, ActivityCardRef, ActivityRuntimeRef, GameActivityState,
};
use crate::games::icons::RgbaIcon;
use crate::games::libraries::{
    get_friendly_game_name_from_executable, win32_dirname, DiscoveredGame, GameLibrary,
};
use crate::hardware::devices::ConnectionKind;
use crate::hardware::presentation::MouseStatusNormalizer;
use crate::process::matching::SelectionSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollingFailureKind {
    Discovery,
    HidOpen,
    HidTransaction,
}

impl PollingFailureKind {
    pub fn diag_category(&self) -> &'static str {
        match self {
            Self::Discovery => "discovery",
            Self::HidOpen | Self::HidTransaction => "hid_transaction",
        }
    }

    pub fn diag_stage(&self) -> &'static str {
        match self {
            Self::Discovery => "discovery",
            Self::HidOpen => "hid_open",
            Self::HidTransaction => "hid_transaction",
        }
    }

    pub fn ui_status_segment(&self) -> &'static str {
        match self {
            Self::Discovery => "HID interface not found",
            Self::HidOpen => "HID open failed",
            Self::HidTransaction => "HID transaction failed",
        }
    }

    pub fn ui_badge_label(&self) -> &'static str {
        match self {
            Self::Discovery => "DISCOVERY FAILED",
            Self::HidOpen => "HID ACCESS FAILED",
            Self::HidTransaction => "HID TRANSACTION FAILED",
        }
    }

    pub fn ui_detail_prefix(&self) -> &'static str {
        match self {
            Self::Discovery => "Discovery failure",
            Self::HidOpen => "HID open failure",
            Self::HidTransaction => "HID transaction failure",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedDeviceIdentity {
    pub backend: String,
    pub device_name: String,
    pub connection: Option<ConnectionKind>,
    pub vendor_id: u16,
    pub product_id: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollingFailure {
    pub kind: PollingFailureKind,
    pub message: String,
    pub detected: Option<DetectedDeviceIdentity>,
}

#[derive(Debug, Clone)]
pub struct RuntimeStatus {
    pub enabled: bool,
    pub process_name: Option<String>,
    pub executable_path: Option<String>,
    pub matched_process_name: Option<String>,
    pub matched_executable_path: Option<String>,
    pub matched_process: Option<String>,
    pub source: SelectionSource,
    pub detection_mode: Option<DetectionMode>,
    pub requested_target: u32,
    pub target_rate: u32,
    pub current_rate: Option<u32>,
    pub game_id: Option<String>,
    pub game_name: Option<String>,
    pub provider: Option<String>,
    pub backend: Option<String>,
    pub device_name: Option<String>,
    pub detected_vendor_id: Option<u16>,
    pub detected_product_id: Option<u16>,
    pub connection: Option<ConnectionKind>,
    pub battery_percent: Option<u8>,
    pub charging: Option<bool>,
    pub battery_error: Option<String>,
    pub queries_paused: bool,
    pub turbo_supported: bool,
    pub turbo_mode: Option<bool>,
    pub turbo_error: Option<String>,
    pub turbo_mode_ambiguous: bool,
    pub error: Option<String>,
    pub error_kind: Option<PollingFailureKind>,
}

impl Default for RuntimeStatus {
    fn default() -> Self {
        Self {
            enabled: true,
            process_name: None,
            executable_path: None,
            matched_process_name: None,
            matched_executable_path: None,
            matched_process: None,
            source: SelectionSource::Inactive,
            detection_mode: None,
            requested_target: 500,
            target_rate: 500,
            current_rate: None,
            game_id: None,
            game_name: None,
            provider: None,
            backend: None,
            device_name: None,
            detected_vendor_id: None,
            detected_product_id: None,
            connection: None,
            battery_percent: None,
            charging: None,
            battery_error: None,
            queries_paused: false,
            turbo_supported: false,
            turbo_mode: None,
            turbo_error: None,
            turbo_mode_ambiguous: false,
            error: None,
            error_kind: None,
        }
    }
}

impl RuntimeStatus {
    pub fn apply_polling_failure(&mut self, failure: &PollingFailure) {
        self.queries_paused = false;
        self.current_rate = None;
        self.battery_percent = None;
        self.charging = None;
        self.battery_error = None;
        self.turbo_supported = false;
        self.turbo_mode = None;
        self.turbo_error = None;
        self.error = Some(failure.message.clone());
        self.error_kind = Some(failure.kind);

        if let Some(dev) = &failure.detected {
            self.backend = Some(dev.backend.clone());
            self.device_name = Some(dev.device_name.clone());
            self.connection = dev.connection;
            self.detected_vendor_id = Some(dev.vendor_id);
            self.detected_product_id = Some(dev.product_id);
        } else {
            self.backend = None;
            self.device_name = None;
            self.connection = None;
            self.detected_vendor_id = None;
            self.detected_product_id = None;
        }
    }

    pub fn raw_mouse_status_text(&self) -> String {
        let Some(dev_name) = self.device_name.as_deref().filter(|s| !s.trim().is_empty()) else {
            return if !self.enabled {
                "Mouse detection paused".to_string()
            } else {
                "No supported mouse connected".to_string()
            };
        };

        let mut parts = vec![format!("Mouse: {dev_name}")];
        match self.connection {
            Some(ConnectionKind::Wired) => parts.push("Wired".to_string()),
            Some(ConnectionKind::Wireless) => parts.push("Wireless".to_string()),
            None => {}
        }
        if self.charging == Some(true) {
            parts.push("Charging".to_string());
        } else if self.charging == Some(false) && self.connection == Some(ConnectionKind::Wired) {
            parts.push("Not charging".to_string());
        }
        if self.turbo_supported {
            if let Some(turbo) = self.turbo_mode {
                parts.push(if turbo {
                    "Turbo on".to_string()
                } else {
                    "Turbo off".to_string()
                });
            }
        }
        if self.backend.as_deref() == Some("pulsar-x2-crazylight") && self.turbo_error.is_some() {
            parts.push("Turbo unavailable".to_string());
        }
        if self.error.is_some() {
            parts.push(
                self.error_kind
                    .map(|k| k.ui_status_segment())
                    .unwrap_or("Communication error")
                    .to_string(),
            );
        }
        parts.join(" · ")
    }

    pub fn normalized_mouse_status_text(&self, normalizer: &mut MouseStatusNormalizer) -> String {
        normalizer.normalize(&self.raw_mouse_status_text())
    }

    pub fn mouse_status_tooltip(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(pct) = self.battery_percent {
            if self.queries_paused {
                parts.push(format!("{pct}% battery (cached while idle)"));
            } else {
                parts.push(format!("{pct}% battery"));
            }
        } else if self.charging == Some(true) {
            parts.push("Battery percentage unavailable".to_string());
        }
        if self.turbo_supported && self.turbo_mode_ambiguous {
            parts.push("Turbo off: matching game copies have different Turbo settings".to_string());
        }
        if let Some(err) = self.error.as_deref().filter(|s| !s.is_empty()) {
            let prefix = self
                .error_kind
                .map(|k| k.ui_detail_prefix())
                .unwrap_or("Error");
            if let (Some(vid), Some(pid)) = (self.detected_vendor_id, self.detected_product_id) {
                parts.push(format!("{prefix} ({vid:04X}:{pid:04X}): {err}"));
            } else {
                parts.push(format!("{prefix}: {err}"));
            }
        }
        if let Some(err) = self.battery_error.as_deref().filter(|s| !s.is_empty()) {
            parts.push(err.to_string());
        }
        if let Some(err) = self.turbo_error.as_deref().filter(|s| !s.is_empty()) {
            parts.push(err.to_string());
        }
        parts.join(" · ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorRule {
    pub target: String,
    pub polling_rate: Option<u32>,
    pub detection_mode: RuleDetectionMode,
    pub turbo_mode: bool,
    pub is_path_rule: bool,
}

impl EditorRule {
    pub fn from_entry(entry: &RuleEntry) -> Self {
        Self {
            target: entry.raw_target.clone(),
            polling_rate: if entry.uses_default_polling_rate {
                None
            } else {
                entry.polling_rate
            },
            detection_mode: entry.detection_mode,
            turbo_mode: entry.turbo_mode,
            is_path_rule: entry.executable_path.is_some(),
        }
    }

    pub fn to_config_line(&self) -> Result<String, String> {
        let target = self.target.trim();
        if target.is_empty() {
            return Err("Each game override needs an executable and polling rate".to_string());
        }
        let rate = self
            .polling_rate
            .map(|r| r.to_string())
            .unwrap_or_else(|| "default".to_string());
        let mode_suffix = match self.detection_mode {
            RuleDetectionMode::Default => "",
            RuleDetectionMode::Foreground => " foreground",
            RuleDetectionMode::Running => " running",
        };
        let turbo_suffix = if self.turbo_mode { " turbo=on" } else { "" };
        Ok(format!(
            "{} {}{}{}",
            format_rule_target(target),
            rate,
            mode_suffix,
            turbo_suffix
        ))
    }
}

pub fn build_editor_config_entries(rules: &[EditorRule]) -> Result<Vec<RuleEntry>, Vec<String>> {
    let mut lines = Vec::with_capacity(rules.len());
    for rule in rules {
        match rule.to_config_line() {
            Ok(line) => lines.push(line),
            Err(err) => return Err(vec![err]),
        }
    }
    let parsed = parse_process_config(&lines.join("\n"));
    if !parsed.warnings.is_empty() || parsed.entries.len() != rules.len() {
        return Err(if parsed.warnings.is_empty() {
            vec!["Invalid polling rule".to_string()]
        } else {
            parsed.warnings
        });
    }
    Ok(parsed.entries)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameCardKind {
    Auto,
    Manual,
}

#[derive(Debug, Clone)]
pub struct GameCard {
    pub id: String,
    pub name: String,
    pub default_name: String,
    pub custom_name: Option<String>,
    pub hidden: bool,
    pub source: String,
    pub provider: String,
    pub game_root: Option<String>,
    pub executable_path: Option<String>,
    pub process_name: String,
    pub kind: GameCardKind,
    pub customized: bool,
    pub has_rule_override: bool,
    pub polling_rate: Option<u32>,
    pub turbo_mode: bool,
    pub detection_mode: RuleDetectionMode,
    pub override_target: Option<String>,
    pub icon: Option<RgbaIcon>,
}

pub fn rule_matches_game(rule: &EditorRule, game: &DiscoveredGame) -> bool {
    let target = rule.target.trim();
    if target.is_empty() {
        return false;
    }
    if is_full_executable_path(target) {
        if normalize_executable_path(target) == normalize_executable_path(&game.executable_path) {
            return true;
        }
        return !game.game_root.is_empty() && is_path_inside_root(target, &game.game_root);
    }
    let proc_name = normalize_process_name(win32_basename(target));
    !game.process_name.is_empty() && proc_name == normalize_process_name(&game.process_name)
}

pub fn build_game_cards(
    scanned_games: &[DiscoveredGame],
    entries: &[RuleEntry],
    game_metadata: &[GameMetadataEntry],
    icon_loader: &dyn Fn(&str) -> Option<RgbaIcon>,
) -> Vec<GameCard> {
    let rules: Vec<EditorRule> = entries.iter().map(EditorRule::from_entry).collect();
    let metadata = normalize_game_metadata(game_metadata);
    let mut cards = Vec::new();
    let mut used_rules: HashSet<usize> = HashSet::new();

    for game in scanned_games {
        let override_idx = rules
            .iter()
            .enumerate()
            .find(|(idx, rule)| !used_rules.contains(idx) && rule_matches_game(rule, game))
            .map(|(idx, _)| idx);
        let rule_override = override_idx.map(|idx| {
            used_rules.insert(idx);
            &rules[idx]
        });

        let override_exe = rule_override
            .filter(|r| is_full_executable_path(&r.target))
            .map(|r| r.target.clone());
        let card_exe = override_exe.unwrap_or_else(|| game.executable_path.clone());
        let card_proc = rule_override
            .map(|r| win32_basename(&r.target).to_string())
            .unwrap_or_else(|| game.process_name.clone());

        let meta = metadata_for_game(Some(&game.id), Some(&game.game_root), &metadata);
        let default_name = game.name.clone();
        let custom_name = meta.and_then(|m| m.name.clone());
        let hidden = meta.map(|m| m.hidden == Some(true)).unwrap_or(false);
        let has_rule_override = rule_override.is_some();

        let icon = icon_loader(&card_exe);
        cards.push(GameCard {
            id: game.id.clone(),
            name: custom_name.clone().unwrap_or_else(|| default_name.clone()),
            default_name,
            custom_name: custom_name.clone(),
            hidden,
            source: game.source.clone(),
            provider: game.provider.clone(),
            game_root: Some(game.game_root.clone()),
            executable_path: Some(card_exe),
            process_name: card_proc,
            kind: GameCardKind::Auto,
            customized: has_rule_override || custom_name.is_some() || hidden,
            has_rule_override,
            polling_rate: rule_override.and_then(|r| r.polling_rate),
            turbo_mode: rule_override.map(|r| r.turbo_mode).unwrap_or(false),
            detection_mode: rule_override
                .map(|r| r.detection_mode)
                .unwrap_or(RuleDetectionMode::Default),
            override_target: rule_override.map(|r| r.target.clone()),
            icon,
        });
    }

    for (idx, rule) in rules.iter().enumerate() {
        if used_rules.contains(&idx) {
            continue;
        }
        let exe_path = if is_full_executable_path(&rule.target) {
            Some(rule.target.clone())
        } else {
            None
        };
        let default_name = get_friendly_game_name_from_executable(&rule.target);
        let id = normalize_metadata_id(&format!("manual:{}", rule.target));
        let game_root = exe_path
            .as_deref()
            .map(win32_dirname)
            .filter(|s| !s.is_empty());
        let meta = metadata_for_game(Some(&id), game_root.as_deref(), &metadata);
        let custom_name = meta.and_then(|m| m.name.clone());
        let hidden = meta.map(|m| m.hidden == Some(true)).unwrap_or(false);
        let icon = exe_path.as_deref().and_then(icon_loader);

        cards.push(GameCard {
            id,
            name: custom_name.clone().unwrap_or_else(|| default_name.clone()),
            default_name,
            custom_name,
            hidden,
            source: "Manual".to_string(),
            provider: "manual".to_string(),
            game_root,
            executable_path: exe_path,
            process_name: win32_basename(&rule.target).to_string(),
            kind: GameCardKind::Manual,
            customized: true,
            has_rule_override: true,
            polling_rate: rule.polling_rate,
            turbo_mode: rule.turbo_mode,
            detection_mode: rule.detection_mode,
            override_target: Some(rule.target.clone()),
            icon,
        });
    }

    cards.sort_by_key(|a| a.name.to_ascii_lowercase());
    cards
}

pub fn card_activity(
    card: &GameCard,
    runtime: &RuntimeStatus,
    all_cards: &[GameCard],
) -> GameActivityState {
    let refs: Vec<ActivityCardRef<'_>> = all_cards
        .iter()
        .map(|c| ActivityCardRef {
            id: &c.id,
            executable_path: c.executable_path.as_deref(),
            process_name: Some(&c.process_name),
            hidden: c.hidden,
        })
        .collect();
    let card_ref = ActivityCardRef {
        id: &card.id,
        executable_path: card.executable_path.as_deref(),
        process_name: Some(&card.process_name),
        hidden: card.hidden,
    };
    let rt_ref = ActivityRuntimeRef {
        enabled: runtime.enabled,
        matched_process: runtime.matched_process.as_deref(),
        matched_executable_path: runtime.matched_executable_path.as_deref(),
        matched_process_name: runtime.matched_process_name.as_deref(),
        game_id: runtime.game_id.as_deref(),
    };
    get_game_activity(&card_ref, &rt_ref, &refs)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSavePayload {
    pub settings: AppSettings,
    pub rules: Vec<EditorRule>,
    pub game_folders: Vec<String>,
    pub game_metadata: Vec<GameMetadataEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSaveResult {
    pub ok: bool,
    pub payload: Option<SettingsSavePayload>,
    pub warnings: Vec<String>,
}

/// Race-safe revision-numbered save coordinator (exact behavioral parity with commit `a391b45` /
/// `test/settingsSaveRace.test.js`):
/// - In-flight responses from older revisions NEVER overwrite newer local edits.
/// - Obsolete failures are superseded by pending newer revisions.
/// - `flush` / rescan gates wait until the latest revision succeeds before proceeding.
#[derive(Debug, Default)]
pub struct SettingsSaveCoordinator {
    initialized: bool,
    revision: u64,
    in_flight_revision: Option<u64>,
    last_saved_revision: u64,
    rescan_after_save: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveCompleteAction {
    /// Stale response: discard it and immediately dispatch the newest revision.
    DispatchNext(u64),
    /// Latest revision succeeded; apply returned payload and optionally trigger rescan.
    Applied { trigger_rescan: bool },
    /// Latest revision failed; report error and cancel any gated rescan.
    Failed,
}

impl SettingsSaveCoordinator {
    pub fn new(initialized: bool) -> Self {
        Self {
            initialized,
            revision: 0,
            in_flight_revision: None,
            last_saved_revision: 0,
            rescan_after_save: false,
        }
    }

    pub fn mark_initialized(&mut self) {
        self.initialized = true;
    }

    pub fn is_saving(&self) -> bool {
        self.in_flight_revision.is_some()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Record a local edit. Returns `Some(rev)` if a save should be dispatched immediately,
    /// or `None` if an existing save is in flight (the new revision will auto-dispatch on finish)
    /// or state is not initialized yet.
    pub fn schedule_save(&mut self, request_rescan_on_success: bool) -> Option<u64> {
        if !self.initialized {
            return None;
        }
        self.revision += 1;
        if request_rescan_on_success {
            self.rescan_after_save = true;
        }
        if self.in_flight_revision.is_some() {
            None
        } else {
            self.in_flight_revision = Some(self.revision);
            Some(self.revision)
        }
    }

    /// Handle completion of an async save for `completed_revision`.
    pub fn on_save_completed(&mut self, completed_revision: u64, ok: bool) -> SaveCompleteAction {
        if completed_revision != self.revision {
            // Newer edits arrived while this save was in flight: ignore obsolete result/failure
            // and immediately dispatch the newest revision.
            self.in_flight_revision = Some(self.revision);
            return SaveCompleteAction::DispatchNext(self.revision);
        }

        self.in_flight_revision = None;
        if ok {
            self.last_saved_revision = completed_revision;
            let trigger_rescan = self.rescan_after_save;
            self.rescan_after_save = false;
            SaveCompleteAction::Applied { trigger_rescan }
        } else {
            self.rescan_after_save = false;
            SaveCompleteAction::Failed
        }
    }
}

#[derive(Debug, Clone)]
pub struct SettingsSnapshot {
    pub app_version: String,
    pub settings: AppSettings,
    pub rules: Vec<EditorRule>,
    pub game_folders: Vec<String>,
    pub game_metadata: Vec<GameMetadataEntry>,
    pub libraries: Vec<GameLibrary>,
    pub games: Vec<GameCard>,
    pub runtime: RuntimeStatus,
    pub warnings: Vec<String>,
}
