use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use serde_json::{Map, Value};

use crate::app::state::{
    build_editor_config_entries, build_game_cards, DetectedDeviceIdentity, EditorRule,
    PollingFailure, PollingFailureKind, RuntimeStatus, SettingsSavePayload, SettingsSaveResult,
    SettingsSnapshot,
};
use crate::config::app_config::{
    read_app_config, write_app_config, AppConfig, AppSettings, DetectionMode,
};
use crate::config::game_metadata::{is_game_hidden, is_rule_hidden, normalize_game_metadata};
use crate::config::migration::{ensure_config_file, AppPaths};
use crate::config::rates::{parse_polling_rate, resolve_supported_polling_rate};
use crate::config::rules::{
    format_rule_target, is_same_rule_target, parse_process_config, RuleEntry,
};
use crate::config::store::PersistentStore;
use crate::games::icons::get_executable_icon_rgba;
use crate::games::libraries::{
    discover_game_libraries, game_for_executable, scan_library_games, DiscoveredGame, DiscoveryEnv,
    GameLibrary, RealLibraryFs,
};
use crate::hardware::activity::MouseActivityTracker;
use crate::hardware::devices::{
    known_mouse_connection, known_mouse_display_name, ConnectionKind, MouseIdentity,
    CRAZYLIGHT_WIRELESS_PID, LOGITECH_SUPERSTRIKE_RECEIVER_PID,
};
use crate::hardware::idle::{IdleCheckInput, MouseIdlePolicy};
use crate::hardware::logitech_backend::{LogitechBackend, LogitechCache};
use crate::hardware::pulsar_backend::{CrazyLightDiscoveryCache, PulsarCrazyLightBackend};
use crate::hardware::raw_input::{RawMouseEvent, RawMouseFilter};
use crate::hardware::razer_backend::{NusbRazerUsbProvider, RazerBackend};
use crate::hardware::runtime::{select_preferred_mouse_backend, CheckGuard, GuardRunResult};
use crate::hardware::scan::wire::CancelFlag;
use crate::hardware::telemetry::{
    format_mouse_telemetry, MouseTelemetryReader, BATTERY_REFRESH_MS,
    WIRELESS_BACKGROUND_BATTERY_REFRESH_MS,
};
use crate::hardware::turbo::{
    apply_turbo_mode_with_profile, desired_turbo_target, supports_turbo_mode,
};
use crate::hardware::win_hid::close_all_native_hid_output_handles;
use crate::hardware::win_usb_enum::list_usb_devices_native;
use crate::logging::diagnostic::{
    DiagnosticLogger, DiagnosticSessionTarget, DEFAULT_MAX_LOG_FILES,
};
use crate::logging::error_log::ErrorLogger;
use crate::platform::autostart::apply_autostart;
use crate::platform::dialogs::show_message_box;
use crate::process::discovery::{
    get_foreground_process_snapshot, get_running_processes, observe_foreground_process,
    ForegroundMissCache,
};
use crate::process::matching::{
    rule_needs_running_processes, select_configured_polling_rate, select_target_polling_rate,
    MatchOptions, PollingSelection, ProcessInfo, SelectionSource,
};
use crate::tray::icons::{
    get_polling_rate_from_icon_path, load_colorized_rate_icon, load_loading_icon, PixelFormat,
    TrayIconBitmapCache,
};
use crate::tray::shell_tray::{compose_tray_tooltip, TrayMenuState};
use crate::ui::settings_window::{SettingsBackendUpdate, SettingsSharedBridge, SettingsUiAction};
use crate::ui::update_windows::{format_byte_count, UpdateProgressState};
use crate::updater::client::{
    download_file, fetch_json, verify_file_digest, UPDATE_API_URL, UPDATE_RELEASES_URL,
};
use crate::updater::coordinator::{UpdateCheckOutcome, UpdateCoordinator};
use crate::updater::installer::{
    detect_install_kind, launch_detached_native_updater, stage_update_package,
    verify_install_directory_writable, InstallKind,
};
use crate::updater::version::{
    build_recent_changelog_entries, current_app_display_version, is_game_active,
    select_full_package_asset, select_setup_asset, should_show_installed_changelog, ChangelogEntry,
    PendingChangelog, ReleaseInfo,
};

const UPDATE_STARTUP_DELAY: Duration = Duration::from_secs(10);
const UPDATE_POLL_INTERVAL: Duration = Duration::from_secs(3600);
const FOREGROUND_MISS_RECHECK_INTERVAL: Duration = Duration::from_millis(250);
const FOREGROUND_SETTLE_DELAY: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedWirelessState {
    pub requested_target: u32,
    pub turbo_target: bool,
    pub selection_key: String,
    pub detection_enabled: bool,
    pub selected_mouse: Option<MouseIdentity>,
    pub selection_generation: u64,
}

impl VerifiedWirelessState {
    pub fn matches(&self, other: &Self) -> bool {
        let same_mouse = match (&self.selected_mouse, &other.selected_mouse) {
            (Some(a), Some(b)) => a.same_known_mouse(b),
            (None, None) => true,
            _ => false,
        };
        self.requested_target == other.requested_target
            && self.turbo_target == other.turbo_target
            && self.selection_key == other.selection_key
            && self.detection_enabled == other.detection_enabled
            && self.selection_generation == other.selection_generation
            && same_mouse
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WirelessWaitInput {
    pub monitor_ready: bool,
    pub remaining_until_idle_ms: u64,
    pub battery_polling_enabled: bool,
    pub remaining_until_battery_ms: u64,
    pub in_miss_grace: bool,
}

/// Computes the next wait duration for a verified active wireless CrazyLight in pure
/// foreground mode. When Raw Input monitoring is unavailable (`monitor_ready == false`),
/// idle-pause tracking is disabled so an expired idle deadline never causes a 50 ms spin loop.
pub fn compute_verified_wireless_wait(input: &WirelessWaitInput) -> Option<Duration> {
    let until_idle = input.monitor_ready.then_some(input.remaining_until_idle_ms);
    let until_batt = input
        .battery_polling_enabled
        .then_some(input.remaining_until_battery_ms);
    let mut next_ms = match (until_idle, until_batt) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    if input.in_miss_grace {
        let grace_ms = FOREGROUND_MISS_RECHECK_INTERVAL.as_millis() as u64;
        next_ms = Some(next_ms.map_or(grace_ms, |m| m.min(grace_ms)));
    }
    next_ms.map(|ms| Duration::from_millis(ms.max(50)))
}

/// Returns true when a timeout wake for a verified wireless CrazyLight actually requires
/// running a polling check (miss grace, due battery read, or due idle-pause with ready monitor).
pub fn wireless_timeout_should_check(input: &WirelessWaitInput) -> bool {
    if input.in_miss_grace {
        return true;
    }
    if input.battery_polling_enabled && input.remaining_until_battery_ms == 0 {
        return true;
    }
    input.monitor_ready && input.remaining_until_idle_ms == 0
}

/// Total checks allowed while the screen is locked or the display is off when the
/// transition check fails or does not land on the inactive target (first attempt included).
pub const INACTIVE_SCREEN_MAX_CHECK_ATTEMPTS: u8 = 3;

/// Recheck policy while the screen is locked or the display is off, for every backend
/// (Razer included): the transition check applies the inactive rate once, then RAPR sends no
/// further device traffic until unlock / display-on. Only an unsettled transition check is
/// retried, at the normal polling interval, up to [`INACTIVE_SCREEN_MAX_CHECK_ATTEMPTS`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct InactiveScreenChecks {
    settled: bool,
    failed_attempts: u8,
}

impl InactiveScreenChecks {
    /// Re-arms the policy on a lock/unlock or display transition, or on an invalidating
    /// event (USB change, system resume) that warrants a fresh attempt budget.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Records the outcome of a check that ran while the screen was inactive.
    pub fn record(&mut self, settled: bool) {
        if settled {
            self.settled = true;
        } else {
            self.settled = false;
            self.failed_attempts = self.failed_attempts.saturating_add(1);
        }
    }

    pub fn is_settled(&self) -> bool {
        self.settled
    }

    /// True only while an unsettled check still has retry budget left.
    pub fn retry_pending(&self) -> bool {
        !self.settled
            && self.failed_attempts > 0
            && self.failed_attempts < INACTIVE_SCREEN_MAX_CHECK_ATTEMPTS
    }

    /// Wait before the next polling check while the screen is inactive: a bounded retry,
    /// otherwise none (the worker sleeps until unlock, display-on, or another OS event).
    pub fn next_wait(&self, interval: Duration) -> Option<Duration> {
        self.retry_pending().then_some(interval)
    }
}

pub struct VerifiedWirelessFastPathInput<'a> {
    pub first_run: bool,
    pub force_usb_refresh: bool,
    pub was_verified_wireless: bool,
    pub was_paused: bool,
    pub settings_open: bool,
    pub display_or_session_inactive: bool,
    pub cached: Option<&'a VerifiedWirelessState>,
    pub current: &'a VerifiedWirelessState,
    pub monitor_ready: bool,
    pub remaining_until_idle_ms: u64,
    pub battery_polling_enabled: bool,
    pub battery_due: bool,
}

/// Returns true when `check_polling_rate` can skip USB discovery and HID I/O safely.
/// Any change in selected mouse identity or selection generation invalidates the fast path.
pub fn can_use_verified_wireless_fast_path(input: &VerifiedWirelessFastPathInput<'_>) -> bool {
    if input.first_run
        || input.force_usb_refresh
        || !input.was_verified_wireless
        || input.settings_open
    {
        return false;
    }
    let Some(cached) = input.cached else {
        return false;
    };
    if !cached.matches(input.current) {
        return false;
    }
    if input.display_or_session_inactive {
        return true;
    }
    let idle_due = input.monitor_ready && input.remaining_until_idle_ms == 0;
    let batt_due = input.battery_polling_enabled && input.battery_due;
    (input.was_paused && idle_due) || (!input.was_paused && !idle_due && !batt_due)
}

fn foreground_key(proc_info: Option<&ProcessInfo>) -> String {
    match proc_info {
        Some(p) => format!(
            "{}|{}",
            p.normalized_name(),
            p.normalized_path().unwrap_or_default()
        ),
        None => String::new(),
    }
}

/// Its agent is the part that controls the mouse. The updater service always runs.
fn is_g_hub_running() -> bool {
    get_running_processes().is_ok_and(|processes| {
        let mut names = processes.iter().map(ProcessInfo::normalized_name);
        names.any(|name| name.starts_with("lghub_agent"))
    })
}

fn epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn is_isolated_user_data_override() -> bool {
    std::env::var("RAPR_USER_DATA_DIR")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
}

fn monotonic_ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOperation {
    Idle,
    Checking,
    Downloading,
    Installing,
}

#[derive(Debug, Clone)]
pub enum WorkerCommand {
    ForegroundChanged {
        event_hwnd: Option<isize>,
        is_foreground_event: bool,
    },
    RawMouse(RawMouseEvent),
    DeviceChanged,
    SessionLocked(bool),
    DisplayOff(bool),
    SystemSuspending,
    SystemResumed,
    ToggleDetection(bool),
    SettingsWindowOpen(bool),
    SaveSettings {
        revision: u64,
        payload: SettingsSavePayload,
    },
    RescanLibraries,
    PickWindowCaptured(ProcessInfo),
    CheckUpdates {
        manual: bool,
    },
    PromptAnswered {
        release: ReleaseInfo,
        install: bool,
    },
    /// A mouse scan wants the mouse to itself. `ready` is answered once no check is running.
    ScanStarted {
        ready: std::sync::mpsc::Sender<()>,
        cancel: CancelFlag,
    },
    ScanEnded,
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum UiNotification {
    UpdateTray {
        icon_name: String,
        tooltip: String,
        rate_for_battery: Option<u32>,
        battery_percent: Option<u8>,
        charging: Option<bool>,
        has_device: bool,
        menu: TrayMenuState,
    },
    ShowUpdatePrompt {
        release: ReleaseInfo,
        current_version: String,
    },
    ShowUpdateProgress {
        version: String,
    },
    CloseUpdateProgress,
    ShowUpdateChangelog {
        releases: Vec<ChangelogEntry>,
    },
    ShowMessageBox {
        title: String,
        message: String,
        is_error: bool,
    },
    QuitApp,
}

struct WorkerSignal {
    queue: Mutex<Vec<WorkerCommand>>,
    cvar: Condvar,
}

impl WorkerSignal {
    fn new() -> Self {
        Self {
            queue: Mutex::new(Vec::new()),
            cvar: Condvar::new(),
        }
    }

    fn push(&self, cmd: WorkerCommand) {
        if let Ok(mut q) = self.queue.lock() {
            q.push(cmd);
            self.cvar.notify_one();
        }
    }

    fn drain_or_wait(&self, timeout: Option<Duration>) -> Vec<WorkerCommand> {
        let Ok(mut q) = self.queue.lock() else {
            return Vec::new();
        };
        if !q.is_empty() {
            return std::mem::take(&mut *q);
        }
        match timeout {
            Some(dur) => {
                let (mut guard, _) = self
                    .cvar
                    .wait_timeout(q, dur)
                    .unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *guard)
            }
            None => {
                let mut guard = self.cvar.wait(q).unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *guard)
            }
        }
    }
}

pub struct SharedAppRuntime {
    pub paths: AppPaths,
    pub app_display_version: String,
    pub start_instant: Instant,
    pub error_logger: ErrorLogger,
    pub settings_bridge: Arc<SettingsSharedBridge>,
    pub runtime_snapshot: Mutex<RuntimeStatus>,
    pub tray_menu_state: Mutex<TrayMenuState>,
    pub update_progress_state: Arc<Mutex<UpdateProgressState>>,
    pub ui_events: Mutex<Vec<UiNotification>>,
    pub store: Mutex<PersistentStore>,
    pub libraries: Mutex<Vec<GameLibrary>>,
    pub scanned_games: Mutex<Vec<DiscoveredGame>>,
    pub activity_tracker: Arc<Mutex<MouseActivityTracker>>,
    pub settings_window_open: AtomicBool,
    pub picking_window: AtomicBool,
    pub worker_wants_mouse_wake: AtomicBool,
    pub session_or_display_inactive: AtomicBool,
    /// The device path of the mouse that was used last, of any brand.
    pub last_moved_mouse: Arc<Mutex<Option<String>>>,
    worker_signal: Arc<WorkerSignal>,
    ui_hwnd: Mutex<isize>,
    settings_hwnd: Mutex<isize>,
    progress_hwnd: Mutex<isize>,
}

impl SharedAppRuntime {
    pub fn post_worker(&self, cmd: WorkerCommand) {
        self.worker_signal.push(cmd);
    }

    pub fn push_ui_notification(&self, notif: UiNotification) {
        if let Ok(mut q) = self.ui_events.lock() {
            q.push(notif);
        }
        self.wake_ui_window();
    }

    #[cfg(windows)]
    pub fn wake_ui_window(&self) {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
        if let Ok(raw) = self.ui_hwnd.lock() {
            if *raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(*raw as *mut _)),
                        WM_APP_BACKEND_NOTIFY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }

    #[cfg(not(windows))]
    pub fn wake_ui_window(&self) {}

    #[cfg(windows)]
    pub fn invalidate_settings_window(&self) {
        use windows::Win32::Foundation::HWND;
        if let Ok(raw) = self.settings_hwnd.lock() {
            if *raw != 0 {
                crate::ui::win32_host::win32_impl::invalidate_window(HWND(*raw as *mut _));
            }
        }
    }

    #[cfg(not(windows))]
    pub fn invalidate_settings_window(&self) {}

    #[cfg(windows)]
    pub fn invalidate_progress_window(&self) {
        use windows::Win32::Foundation::HWND;
        if let Ok(raw) = self.progress_hwnd.lock() {
            if *raw != 0 {
                crate::ui::win32_host::win32_impl::invalidate_window(HWND(*raw as *mut _));
            }
        }
    }

    #[cfg(not(windows))]
    pub fn invalidate_progress_window(&self) {}

    pub fn load_settings_snapshot(&self) -> SettingsSnapshot {
        let cfg = read_app_config(&self.paths.config_ini);
        let env = DiscoveryEnv::from_system();
        let libs = discover_game_libraries(
            &cfg.game_folders,
            cfg.settings.auto_detect_games,
            &env,
            &RealLibraryFs,
        );
        let scanned = scan_library_games(&libs, &RealLibraryFs);
        let cards = build_game_cards(
            &scanned,
            &cfg.entries,
            &cfg.game_metadata,
            &get_executable_icon_rgba,
        );

        if let Ok(mut g) = self.libraries.lock() {
            *g = libs.clone();
        }
        if let Ok(mut g) = self.scanned_games.lock() {
            *g = scanned;
        }
        let runtime = self
            .runtime_snapshot
            .lock()
            .map(|r| r.clone())
            .unwrap_or_default();

        SettingsSnapshot {
            app_version: self.app_display_version.clone(),
            settings: cfg.settings,
            rules: cfg.entries.iter().map(EditorRule::from_entry).collect(),
            game_folders: cfg.game_folders,
            game_metadata: cfg.game_metadata,
            libraries: libs,
            games: cards,
            runtime,
            warnings: cfg.warnings,
        }
    }
}

#[cfg(windows)]
const WM_APP_BACKEND_NOTIFY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 20;

fn get_polling_rate_icon_name(polling_rate: u32, is_active: bool) -> String {
    if polling_rate == 8000 {
        "8000a.png".to_string()
    } else if is_active {
        format!("{polling_rate}a.png")
    } else {
        format!("{polling_rate}.png")
    }
}

/// How long quitting waits for a cancelled scan. One read can take a few seconds to give up.
const SCAN_STOP_TIMEOUT: Duration = Duration::from_secs(6);

struct BackendEngine {
    shared: Arc<SharedAppRuntime>,
    settings: AppSettings,
    cached_config: Option<(bool, Option<SystemTime>, u64, AppConfig)>,
    has_running_mode_rules: bool,
    session_locked: bool,
    display_off: bool,
    inactive_screen_checks: InactiveScreenChecks,
    /// Outcome of the most recent polling check: false after an error, a rate that did not
    /// land on the target, or a failed Turbo transaction.
    last_check_settled: bool,
    force_usb_refresh: bool,
    verified_wireless_state: Option<VerifiedWirelessState>,
    last_active_profile: Option<u8>,
    detection_enabled: bool,
    turbo_automation_used: bool,
    last_polling_error: Option<String>,
    last_rate_warning: Option<String>,
    library_config_key: String,
    foreground_cache: ForegroundMissCache,
    last_foreground_key: Option<String>,
    pending_foreground_event: Option<(Option<isize>, bool)>,
    foreground_settle_deadline: Option<Instant>,
    diagnostic_logger: DiagnosticLogger,
    activity_tracker: Arc<Mutex<MouseActivityTracker>>,
    crazylight_cache: Arc<CrazyLightDiscoveryCache>,
    logitech_cache: Arc<LogitechCache>,
    idle_policy: MouseIdlePolicy,
    telemetry_reader: MouseTelemetryReader,
    check_guard: CheckGuard,
    runtime: RuntimeStatus,
    verified_tray: Option<(String, String)>,
    last_tray_key: String,
    last_verified_wireless_crazylight: bool,
    update_coordinator: UpdateCoordinator,
    update_operation: UpdateOperation,
    next_auto_update_check: Option<Instant>,
    updates_enabled_env: bool,
    scoop_managed: bool,
    /// Mouse scans that have started and not ended. No check runs while there is one.
    active_scans: Vec<CancelFlag>,
}

impl BackendEngine {
    fn new(shared: Arc<SharedAppRuntime>, initial_settings: AppSettings) -> Self {
        let initial_battery_history: Option<HashMap<String, Value>> = shared
            .store
            .lock()
            .ok()
            .and_then(|s| s.get("mouseBatteryHistory"));

        let store_for_battery = Arc::clone(&shared);
        let telemetry_reader = MouseTelemetryReader::new(initial_battery_history, move |history| {
            if let Ok(mut store) = store_for_battery.store.lock() {
                let _ = store.set("mouseBatteryHistory", history);
            }
        });

        let (initial_pending, last_checked_at) = shared
            .store
            .lock()
            .ok()
            .map(|s| {
                let pending: Option<ReleaseInfo> = s.get("updates.pendingRelease");
                let last: i64 = s.get("updates.lastCheckedAt").unwrap_or(0);
                (pending, last)
            })
            .unwrap_or((None, 0));

        let update_coordinator = UpdateCoordinator::new(
            shared.app_display_version.clone(),
            initial_pending.clone(),
            last_checked_at,
        );
        if update_coordinator.pending_release().is_none() && initial_pending.is_some() {
            if let Ok(mut s) = shared.store.lock() {
                let _ = s.delete("updates.pendingRelease");
            }
        }

        let scoop_managed = std::env::current_exe()
            .is_ok_and(|exe| detect_install_kind(&exe) == InstallKind::Scoop);
        let updates_enabled_env = !scoop_managed
            && (!cfg!(debug_assertions)
                || std::env::var("RAPR_ENABLE_UPDATES").ok().as_deref() == Some("1"));
        let next_auto_update_check =
            if updates_enabled_env && initial_settings.automatic_update_checks {
                Some(Instant::now() + UPDATE_STARTUP_DELAY)
            } else {
                None
            };

        let runtime = RuntimeStatus {
            requested_target: initial_settings.inactive_polling_rate,
            target_rate: initial_settings.inactive_polling_rate,
            ..Default::default()
        };

        let activity_tracker = Arc::clone(&shared.activity_tracker);
        Self {
            diagnostic_logger: DiagnosticLogger::new(
                shared.paths.diagnostic_logs_dir.clone(),
                DEFAULT_MAX_LOG_FILES,
            ),
            shared,
            settings: initial_settings,
            cached_config: None,
            has_running_mode_rules: false,
            session_locked: false,
            display_off: false,
            inactive_screen_checks: InactiveScreenChecks::default(),
            last_check_settled: true,
            force_usb_refresh: true,
            verified_wireless_state: None,
            last_active_profile: None,
            detection_enabled: true,
            turbo_automation_used: false,
            last_polling_error: None,
            last_rate_warning: None,
            library_config_key: String::new(),
            foreground_cache: ForegroundMissCache::new(),
            last_foreground_key: None,
            pending_foreground_event: None,
            foreground_settle_deadline: None,
            activity_tracker,
            crazylight_cache: Arc::new(CrazyLightDiscoveryCache::new()),
            logitech_cache: Arc::default(),
            idle_policy: MouseIdlePolicy::new(0),
            telemetry_reader,
            check_guard: CheckGuard::new(),
            runtime,
            verified_tray: None,
            last_tray_key: String::new(),
            last_verified_wireless_crazylight: false,
            update_coordinator,
            update_operation: UpdateOperation::Idle,
            next_auto_update_check,
            updates_enabled_env,
            scoop_managed,
            active_scans: Vec::new(),
        }
    }

    fn load_config_cached(&mut self) -> AppConfig {
        let path = &self.shared.paths.config_ini;
        let meta_key = std::fs::metadata(path)
            .map(|m| (false, m.modified().ok(), m.len()))
            .or_else(|_| {
                std::fs::metadata(crate::config::app_config::config_backup_path(path))
                    .map(|m| (true, m.modified().ok(), m.len()))
            })
            .ok();
        if let (
            Some((backup, mtime, len)),
            Some((cached_backup, cached_mtime, cached_len, cached_cfg)),
        ) = (meta_key, self.cached_config.as_ref())
        {
            if backup == *cached_backup && mtime == *cached_mtime && len == *cached_len {
                return cached_cfg.clone();
            }
        }
        let cfg = read_app_config(&self.shared.paths.config_ini);
        for w in &cfg.warnings {
            self.shared.error_logger.log(w, true);
        }
        if let Some((backup, mtime, len)) = meta_key {
            self.cached_config = Some((backup, mtime, len, cfg.clone()));
        } else {
            self.cached_config = None;
        }
        cfg
    }

    fn wireless_battery_interval_ms(&self) -> i64 {
        if self.shared.settings_window_open.load(Ordering::Relaxed) {
            BATTERY_REFRESH_MS
        } else {
            WIRELESS_BACKGROUND_BATTERY_REFRESH_MS
        }
    }

    fn wireless_battery_polling_enabled(&self) -> bool {
        self.settings.background_battery_polling
            || self.shared.settings_window_open.load(Ordering::Relaxed)
    }

    fn sync_shared_wake_flags(&self) {
        let inactive_screen = self.session_locked || self.display_off;
        self.shared
            .session_or_display_inactive
            .store(inactive_screen, Ordering::Relaxed);
        let wants_wake = !inactive_screen
            && (self.idle_policy.is_paused() || !self.last_verified_wireless_crazylight);
        self.shared
            .worker_wants_mouse_wake
            .store(wants_wake, Ordering::Relaxed);
    }

    fn current_menu_state(&self) -> TrayMenuState {
        let update_label = if self.scoop_managed {
            "Updates managed by Scoop".to_string()
        } else {
            match self.update_operation {
                UpdateOperation::Checking => "Checking for Updates...".to_string(),
                UpdateOperation::Downloading => "Downloading Update...".to_string(),
                UpdateOperation::Installing => "Installing Update...".to_string(),
                UpdateOperation::Idle => match self.update_coordinator.pending_release() {
                    Some(rel) => format!("Update Available: {}", rel.tag_name),
                    None => "Check for Updates".to_string(),
                },
            }
        };
        TrayMenuState {
            detection_enabled: self.detection_enabled,
            picking_window: self.shared.picking_window.load(Ordering::Relaxed),
            update_label,
            update_enabled: self.updates_enabled_env
                && self.update_operation == UpdateOperation::Idle,
        }
    }

    fn push_tray(&mut self, icon_name: &str, primary_tooltip: &str) {
        let rate = get_polling_rate_from_icon_path(icon_name);
        let mouse_details = if self.runtime.device_name.is_some() {
            let formatted = format_mouse_telemetry(
                self.runtime.connection,
                self.runtime.battery_percent,
                self.runtime.charging,
                self.runtime.queries_paused,
            );
            if formatted.is_empty() {
                None
            } else {
                Some(formatted)
            }
        } else {
            None
        };
        let full_tooltip = compose_tray_tooltip(
            primary_tooltip,
            mouse_details.as_deref(),
            self.runtime.turbo_supported && self.runtime.turbo_mode_ambiguous,
        );
        let menu = self.current_menu_state();
        if let Ok(mut m) = self.shared.tray_menu_state.lock() {
            *m = menu.clone();
        }
        self.shared
            .push_ui_notification(UiNotification::UpdateTray {
                icon_name: icon_name.to_string(),
                tooltip: full_tooltip,
                rate_for_battery: rate,
                battery_percent: self.runtime.battery_percent,
                charging: self.runtime.charging,
                has_device: self.runtime.device_name.is_some(),
                menu,
            });
    }

    fn publish_runtime_to_ui(&self) {
        let mut snap = self.runtime.clone();
        snap.enabled = self.detection_enabled;
        if let Ok(mut g) = self.shared.runtime_snapshot.lock() {
            *g = snap.clone();
        }
        if self.shared.settings_window_open.load(Ordering::Relaxed) {
            self.shared
                .settings_bridge
                .push(SettingsBackendUpdate::Runtime(snap));
            self.shared.invalidate_settings_window();
        }
    }

    fn sync_libraries(&mut self, settings: &AppSettings, game_folders: &[String], force: bool) {
        let key = serde_json::json!({
            "auto": settings.auto_detect_games,
            "folders": game_folders,
        })
        .to_string();
        if !force && key == self.library_config_key {
            return;
        }
        let env = DiscoveryEnv::from_system();
        let libs = discover_game_libraries(
            game_folders,
            settings.auto_detect_games,
            &env,
            &RealLibraryFs,
        );
        if let Ok(mut g) = self.shared.libraries.lock() {
            *g = libs;
        }
        self.library_config_key = key;
    }

    fn record_diag(
        &mut self,
        event: &str,
        details: Map<String, Value>,
        verbose: bool,
        key: Option<&str>,
    ) {
        self.diagnostic_logger
            .record(event, &details, verbose, key, Timestamp::now());
    }

    fn run_guarded_check(&mut self, first_run: bool) {
        if !self.active_scans.is_empty() {
            // `ScanEnded` runs a full check, which picks up whatever this one was for.
            return;
        }
        let res = self.check_guard.try_run(|| ());
        match res {
            GuardRunResult::Skipped => {
                let mut m = Map::new();
                m.insert(
                    "reason".to_string(),
                    Value::String("previous check still running".to_string()),
                );
                self.record_diag("polling_check_skipped", m, true, None);
            }
            GuardRunResult::Ran { .. } => {
                self.check_polling_rate(first_run);
            }
        }
    }

    fn check_polling_rate(&mut self, first_run: bool) {
        self.last_check_settled = true;
        self.check_polling_rate_inner(first_run);
        if self.session_locked || self.display_off {
            self.inactive_screen_checks.record(self.last_check_settled);
        }
    }

    fn check_polling_rate_inner(&mut self, first_run: bool) {
        let now_mono = monotonic_ms(self.shared.start_instant);
        let now_epoch = epoch_ms();
        let was_verified_wireless = self.last_verified_wireless_crazylight;
        let was_paused = self.idle_policy.is_paused();
        let cfg = self.load_config_cached();
        self.settings = cfg.settings.clone();
        self.sync_libraries(&cfg.settings, &cfg.game_folders, false);

        let active_entries: Vec<RuleEntry> = cfg
            .entries
            .iter()
            .filter(|e| !is_rule_hidden(e, &cfg.game_metadata))
            .cloned()
            .collect();

        self.has_running_mode_rules = active_entries
            .iter()
            .any(|e| rule_needs_running_processes(e, self.settings.detection_mode));
        let display_or_session_inactive = self.session_locked || self.display_off;

        self.runtime.queries_paused = false;
        self.last_verified_wireless_crazylight = false;

        let fg_event = self.pending_foreground_event.take();
        let foreground_process = if !self.detection_enabled || display_or_session_inactive {
            if !self.detection_enabled {
                self.foreground_cache.clear();
            }
            self.foreground_settle_deadline = None;
            self.last_foreground_key = Some(String::new());
            None
        } else {
            let expected_fg_hwnd = fg_event.and_then(|(h, is_fg)| if is_fg { h } else { None });
            let obs = observe_foreground_process(expected_fg_hwnd);
            let resolved = self.foreground_cache.update(obs.process, now_mono);
            self.last_foreground_key = Some(foreground_key(resolved.as_ref()));
            if fg_event.is_some() {
                if obs.certain || self.foreground_cache.is_in_miss_grace() {
                    self.foreground_settle_deadline = None;
                } else {
                    self.foreground_settle_deadline =
                        Some(Instant::now() + FOREGROUND_SETTLE_DELAY);
                }
            }
            resolved
        };

        let needs_running = !display_or_session_inactive
            && (self.settings.diagnostic_logging
                || (self.detection_enabled && self.has_running_mode_rules));

        let mut running_processes: Option<Vec<ProcessInfo>> = None;
        let mut running_error: Option<String> = None;
        if needs_running {
            match get_running_processes() {
                Ok(list) => running_processes = Some(list),
                Err(err) => running_error = Some(err.to_string()),
            }
        }

        // Update diagnostic session (uses running-process matching even in foreground mode)
        let mut logging_matched: Option<String> = None;
        if !self.settings.diagnostic_logging {
            self.diagnostic_logger
                .update_session(false, false, None, Timestamp::now());
        } else if let Some(ref procs) = running_processes {
            let sel = select_target_polling_rate(
                &active_entries,
                procs,
                self.settings.inactive_polling_rate,
                self.settings.default_game_polling_rate,
            );
            logging_matched = sel.matched_process.clone();
            let target = DiagnosticSessionTarget {
                matched_process: sel.matched_process,
                target_rate: sel.target_rate,
            };
            self.diagnostic_logger.update_session(
                true,
                self.settings.verbose_diagnostic_logging,
                Some(&target),
                Timestamp::now(),
            );
        } else if let Some(ref err_msg) = running_error {
            let mut m = Map::new();
            m.insert("error".to_string(), Value::String(err_msg.clone()));
            self.record_diag("running_process_lookup_failed", m, true, Some(err_msg));
        }

        // Compute active selection
        let mut matched_game: Option<DiscoveredGame> = None;
        let selection: PollingSelection = if !self.detection_enabled || display_or_session_inactive
        {
            PollingSelection {
                target_rate: self.settings.inactive_polling_rate,
                matched_process: None,
                matched_process_info: None,
                matched_rule: None,
                matched_detection_mode: None,
                source: SelectionSource::Inactive,
                turbo_mode_ambiguous: false,
            }
        } else {
            if needs_running && running_processes.is_none() {
                let required_for_match = active_entries
                    .iter()
                    .any(|e| rule_needs_running_processes(e, self.settings.detection_mode));
                if required_for_match {
                    let msg = running_error
                        .unwrap_or_else(|| "Running process lookup failed".to_string());
                    self.handle_polling_error(&PollingFailure {
                        kind: PollingFailureKind::Discovery,
                        message: msg,
                        detected: None,
                    });
                    return;
                }
            }

            let configured = select_configured_polling_rate(
                &active_entries,
                &MatchOptions {
                    foreground_process: foreground_process.as_ref(),
                    running_processes: running_processes.as_deref().unwrap_or(&[]),
                    default_detection_mode: self.settings.detection_mode,
                    inactive_polling_rate: self.settings.inactive_polling_rate,
                    default_game_polling_rate: self.settings.default_game_polling_rate,
                },
            );
            if configured.matched_rule.is_some() {
                configured
            } else if let Some(fg_exe) = foreground_process
                .as_ref()
                .and_then(|p| p.executable_path.as_deref())
            {
                let libs = self
                    .shared
                    .libraries
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_default();
                if let Some(game) = game_for_executable(fg_exe, &libs) {
                    if !is_game_hidden(
                        Some(&game.id),
                        Some(&game.game_root),
                        Some(&game.executable_path),
                        &cfg.game_metadata,
                    ) {
                        matched_game = Some(game.clone());
                        PollingSelection {
                            target_rate: self.settings.default_game_polling_rate,
                            matched_process: foreground_process
                                .as_ref()
                                .map(|p| p.process_name.clone()),
                            matched_process_info: foreground_process.clone(),
                            matched_rule: None,
                            matched_detection_mode: Some(DetectionMode::Foreground),
                            source: SelectionSource::Library,
                            turbo_mode_ambiguous: false,
                        }
                    } else {
                        configured
                    }
                } else {
                    configured
                }
            } else {
                configured
            }
        };

        let requested_target = selection.target_rate;
        self.runtime.enabled = self.detection_enabled;
        self.runtime.process_name = foreground_process.as_ref().map(|p| p.process_name.clone());
        self.runtime.executable_path = foreground_process
            .as_ref()
            .and_then(|p| p.executable_path.clone());
        self.runtime.matched_process = selection.matched_process.clone();
        self.runtime.matched_process_name = selection
            .matched_process_info
            .as_ref()
            .map(|p| p.process_name.clone())
            .or_else(|| matched_game.as_ref().map(|g| g.process_name.clone()));
        self.runtime.matched_executable_path = selection
            .matched_process_info
            .as_ref()
            .and_then(|p| p.executable_path.clone())
            .or_else(|| matched_game.as_ref().map(|g| g.executable_path.clone()));
        self.runtime.source = selection.source;
        self.runtime.detection_mode = selection.matched_detection_mode;
        self.runtime.requested_target = requested_target;
        self.runtime.target_rate = requested_target;
        self.runtime.game_id = matched_game.as_ref().map(|g| g.id.clone());
        self.runtime.game_name = matched_game.as_ref().map(|g| g.name.clone());
        self.runtime.provider = matched_game.as_ref().map(|g| g.provider.clone());
        self.runtime.turbo_mode_ambiguous = selection.turbo_mode_ambiguous;
        self.runtime.error = None;

        // Give deferred updater a chance to prompt if we transitioned out of a game
        let rt_source = self.runtime.source;
        let current_ver = self.shared.app_display_version.clone();
        let shared_for_notify = Arc::clone(&self.shared);
        self.update_coordinator.runtime_changed(rt_source, |rel| {
            shared_for_notify.push_ui_notification(UiNotification::ShowUpdatePrompt {
                release: rel.clone(),
                current_version: current_ver.clone(),
            });
            true
        });

        // Diagnostic `detection_selection` event
        {
            let mut m = Map::new();
            m.insert(
                "detectionEnabled".into(),
                Value::Bool(self.detection_enabled),
            );
            m.insert(
                "defaultMode".into(),
                Value::String(if self.detection_enabled {
                    self.settings.detection_mode.as_str().to_string()
                } else {
                    "disabled".to_string()
                }),
            );
            if let Some(mode) = selection.matched_detection_mode {
                m.insert(
                    "matchedMode".into(),
                    Value::String(mode.as_str().to_string()),
                );
            }
            m.insert(
                "source".into(),
                Value::String(selection.source.as_str().to_string()),
            );
            if let Some(ref fg) = foreground_process {
                let desc = match &fg.executable_path {
                    Some(p) => format!("{} ({p})", fg.process_name),
                    None => fg.process_name.clone(),
                };
                m.insert("foregroundProcess".into(), Value::String(desc));
            }
            if let Some(ref rm) = logging_matched {
                m.insert("runningMatchedProcess".into(), Value::String(rm.clone()));
            }
            m.insert(
                "selectedProcess".into(),
                Value::String(
                    selection
                        .matched_process
                        .clone()
                        .unwrap_or_else(|| "inactive".to_string()),
                ),
            );
            m.insert("requestedTarget".into(), Value::from(requested_target));
            if let Some(ref g) = matched_game {
                m.insert("game".into(), Value::String(g.name.clone()));
            }
            m.insert(
                "turboModeAmbiguous".into(),
                Value::Bool(selection.turbo_mode_ambiguous),
            );
            let key = format!(
                "{}|{}|{}|{}|{}|{}|{}",
                if self.detection_enabled {
                    self.settings.detection_mode.as_str()
                } else {
                    "disabled"
                },
                selection
                    .matched_detection_mode
                    .map(|dm| dm.as_str())
                    .unwrap_or("none"),
                selection.source.as_str(),
                selection.matched_process.as_deref().unwrap_or("inactive"),
                selection
                    .matched_process_info
                    .as_ref()
                    .and_then(|p| p.executable_path.as_deref())
                    .unwrap_or("path unavailable"),
                selection.turbo_mode_ambiguous,
                requested_target
            );
            self.record_diag("detection_selection", m, false, Some(&key));
        }

        let manage_turbo = self.turbo_automation_used || cfg.entries.iter().any(|e| e.turbo_mode);
        if !self.detection_enabled {
            self.runtime.battery_percent = None;
            self.runtime.charging = None;
            self.runtime.battery_error = None;
            self.telemetry_reader.reset();
        }
        if !self.detection_enabled && !manage_turbo {
            self.idle_policy.reset();
            self.verified_wireless_state = None;
            self.runtime.current_rate = None;
            self.runtime.backend = None;
            self.runtime.device_name = None;
            self.runtime.detected_vendor_id = None;
            self.runtime.detected_product_id = None;
            self.runtime.connection = None;
            self.runtime.error = None;
            self.runtime.error_kind = None;
            self.runtime.turbo_supported = false;
            self.runtime.turbo_mode = None;
            let mut m = Map::new();
            m.insert("access".into(), Value::Bool(false));
            m.insert("reason".into(), Value::String("disabled".to_string()));
            m.insert("requestedTarget".into(), Value::from(requested_target));
            self.record_diag("usb_access_decision", m, true, None);
            self.publish_runtime_to_ui();
            self.sync_shared_wake_flags();
            return;
        }

        let turbo_target = desired_turbo_target(&selection, self.detection_enabled);
        let selection_key = serde_json::json!([
            selection.matched_process,
            selection.source.as_str(),
            selection.matched_detection_mode.map(|m| m.as_str()),
            selection.turbo_mode_ambiguous,
        ])
        .to_string();
        let (pre_selected_mouse, pre_selection_gen, pre_last_input, pre_monitor_ready) = self
            .activity_tracker
            .lock()
            .ok()
            .map(|t| {
                let sel = t.selected_mouse().cloned();
                let last = sel
                    .as_ref()
                    .map(|m| t.get_last_activity(Some(m)))
                    .unwrap_or(0);
                (sel, t.selection_generation(), last, t.is_monitoring_ready())
            })
            .unwrap_or((None, 0, 0, false));
        let pre_state_key = VerifiedWirelessState {
            requested_target,
            turbo_target,
            selection_key: selection_key.clone(),
            detection_enabled: self.detection_enabled,
            selected_mouse: pre_selected_mouse,
            selection_generation: pre_selection_gen,
        };

        let settings_open = self.shared.settings_window_open.load(Ordering::Relaxed);
        let wireless_batt_interval = self.wireless_battery_interval_ms();
        let pre_remaining_idle = self
            .idle_policy
            .remaining_until_idle_ms(pre_last_input, now_mono);
        let pre_batt_due = self
            .telemetry_reader
            .is_due_with_interval(now_epoch, wireless_batt_interval);
        if can_use_verified_wireless_fast_path(&VerifiedWirelessFastPathInput {
            first_run,
            force_usb_refresh: self.force_usb_refresh,
            was_verified_wireless,
            was_paused,
            settings_open,
            display_or_session_inactive,
            cached: self.verified_wireless_state.as_ref(),
            current: &pre_state_key,
            monitor_ready: pre_monitor_ready,
            remaining_until_idle_ms: pre_remaining_idle,
            battery_polling_enabled: self.wireless_battery_polling_enabled(),
            battery_due: pre_batt_due,
        }) {
            self.last_verified_wireless_crazylight = true;
            self.runtime.queries_paused = if display_or_session_inactive {
                true
            } else {
                was_paused
            };
            self.sync_shared_wake_flags();
            return;
        }
        self.force_usb_refresh = false;

        // Hardware discovery & backend selection
        let usb_devices = match list_usb_devices_native() {
            Ok(d) => d,
            Err(err) => {
                self.handle_polling_error(&PollingFailure {
                    kind: PollingFailureKind::Discovery,
                    message: err.to_string(),
                    detected: None,
                });
                return;
            }
        };

        let hid_platform = crate::hardware::win_hid::native_hid_platform();
        static USB_PROVIDER: NusbRazerUsbProvider = NusbRazerUsbProvider;
        let cl_cache = Arc::clone(&self.crazylight_cache);
        let logitech_cache = Arc::clone(&self.logitech_cache);
        let logitech_logger = self.shared.error_logger.clone();
        let override_onboard_profile = self.settings.override_onboard_profile;
        let err_logger_clone = self.shared.error_logger.clone();
        type DiagEvent = (String, Map<String, Value>);
        let mut diag_events: Vec<DiagEvent> = Vec::new();
        let razer_diag_events: Arc<Mutex<Vec<DiagEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let razer_diag_sink = Arc::clone(&razer_diag_events);

        let backend_sel = select_preferred_mouse_backend(
            &usb_devices,
            Arc::clone(&self.activity_tracker),
            |pref_pid, pref_serial| {
                let sink = Arc::clone(&razer_diag_sink);
                let razer =
                    RazerBackend::new(hid_platform, Some(&USB_PROVIDER), pref_pid, pref_serial)
                        .with_diagnostic_cb(move |event, details| {
                            if let Ok(mut q) = sink.lock() {
                                q.push((event.to_string(), details));
                            }
                        });
                Ok(Box::new(razer))
            },
            |pref_pid, pref_serial, allow_writes| {
                let err_logger = err_logger_clone.clone();
                let pulsar = PulsarCrazyLightBackend::new(
                    hid_platform,
                    Arc::clone(&cl_cache),
                    Some(pref_pid),
                    pref_serial,
                    allow_writes,
                )?
                .with_logger(move |msg, is_err| err_logger.log(msg, is_err));
                Ok(Box::new(pulsar))
            },
            |product_id| {
                let cache = Arc::clone(&logitech_cache);
                let err_logger = logitech_logger.clone();
                let logitech = LogitechBackend::new(hid_platform, cache, product_id)
                    .overriding_onboard_profile(override_onboard_profile, is_g_hub_running)
                    .with_logger(move |msg| err_logger.log(msg, false));
                Ok(Box::new(logitech))
            },
            |event, details| {
                diag_events.push((event.to_string(), details));
            },
        );
        for (ev, det) in diag_events {
            self.record_diag(&ev, det, true, None);
        }

        let mut selection_res = match backend_sel {
            Ok(s) => s,
            Err(err) => {
                self.handle_polling_error(&PollingFailure {
                    kind: PollingFailureKind::Discovery,
                    message: err.to_string(),
                    detected: None,
                });
                return;
            }
        };

        if !self.detection_enabled && selection_res.backend.id() != "pulsar-x2-crazylight" {
            self.publish_runtime_to_ui();
            self.sync_shared_wake_flags();
            return;
        }

        let (conn_gen, last_input, monitor_ready, post_selection_gen) = self
            .activity_tracker
            .lock()
            .map(|t| {
                (
                    t.get_connection_generation(),
                    t.get_last_activity(Some(&selection_res.selected_mouse)),
                    t.is_monitoring_ready(),
                    t.selection_generation(),
                )
            })
            .unwrap_or((0, 0, false, 0));

        let post_state_key = VerifiedWirelessState {
            requested_target,
            turbo_target,
            selection_key: selection_key.clone(),
            detection_enabled: self.detection_enabled,
            selected_mouse: Some(selection_res.selected_mouse.clone()),
            selection_generation: post_selection_gen,
        };

        let full_conn_token = selection_res
            .connection_token
            .as_deref()
            .map(|tok| format!("{tok}:{conn_gen}"));

        let idle_decision = self.idle_policy.decide(&IdleCheckInput {
            mouse: Some(&selection_res.selected_mouse),
            connection_token: full_conn_token.as_deref(),
            last_input_ms: last_input,
            monitor_ready,
            target_rate: requested_target,
            turbo_target,
            enabled: self.detection_enabled,
            selection_key: &selection_key,
            now_ms: now_mono,
        });

        let is_wireless_cl = selection_res.selected_mouse.product_id == CRAZYLIGHT_WIRELESS_PID;
        if !is_wireless_cl {
            self.verified_wireless_state = None;
        }
        let wireless_batt_enabled = self.wireless_battery_polling_enabled();
        let should_read_battery =
            !display_or_session_inactive && (!is_wireless_cl || wireless_batt_enabled);
        let eff_batt_interval = if is_wireless_cl && !settings_open {
            WIRELESS_BACKGROUND_BATTERY_REFRESH_MS
        } else {
            BATTERY_REFRESH_MS
        };

        if idle_decision.pause {
            self.last_verified_wireless_crazylight = true;
            self.verified_wireless_state = Some(post_state_key);
            self.runtime.queries_paused = true;
            let cached_rate = self.runtime.current_rate;
            let active =
                selection.matched_process.is_some() && cached_rate == Some(requested_target);
            if idle_decision.entered_idle {
                close_all_native_hid_output_handles();
                let mut m = Map::new();
                m.insert("idleAgeMs".into(), Value::from(idle_decision.idle_age_ms));
                if let Some(r) = cached_rate {
                    m.insert("lastVerifiedRate".into(), Value::from(r));
                }
                self.record_diag("mouse_queries_paused", m, false, None);
            }
            let idle_key = format!(
                "idle:{}:{:?}:{:?}:{:?}",
                active,
                self.runtime.connection,
                self.runtime.battery_percent,
                self.runtime.charging
            );
            if idle_decision.entered_idle || self.last_tray_key != idle_key {
                let rate_for_icon = cached_rate.unwrap_or(self.settings.inactive_polling_rate);
                let icon_name = get_polling_rate_icon_name(rate_for_icon, active);
                let tip = match cached_rate {
                    Some(r) => {
                        format!("Mouse idle; configuration checks paused; last verified {r} Hz")
                    }
                    None => "Mouse idle; configuration checks paused".to_string(),
                };
                self.push_tray(&icon_name, &tip);
                self.last_tray_key = idle_key;
            }
            self.publish_runtime_to_ui();
            self.sync_shared_wake_flags();
            return;
        }

        let is_usb_present = selection_res.connection_token.is_some();
        let selected_mouse = selection_res.selected_mouse.clone();
        let backend_id = selection_res.backend.id().to_string();
        let fallback_name = known_mouse_display_name(&selected_mouse)
            .map(ToString::to_string)
            .or_else(|| selection_res.backend.name().map(ToString::to_string));
        let fallback_conn = selection_res
            .backend
            .connection()
            .or_else(|| known_mouse_connection(&selected_mouse));

        let build_detected = |name_opt: Option<String>| -> Option<DetectedDeviceIdentity> {
            let name = name_opt.or_else(|| fallback_name.clone())?;
            Some(DetectedDeviceIdentity {
                backend: backend_id.clone(),
                device_name: name,
                connection: fallback_conn,
                vendor_id: selected_mouse.vendor_id,
                product_id: selected_mouse.product_id,
            })
        };

        if idle_decision.skip_verification {
            self.last_verified_wireless_crazylight = true;
            self.verified_wireless_state = Some(post_state_key);
            if idle_decision.resumed {
                let mut m = Map::new();
                m.insert("requestedTarget".into(), Value::from(requested_target));
                self.record_diag("mouse_queries_resumed", m, false, None);
                if let Some((icon_name, tip)) = self.verified_tray.clone() {
                    self.push_tray(&icon_name, &tip);
                    self.last_tray_key.clear();
                }
            }
            if !should_read_battery
                || !self
                    .telemetry_reader
                    .is_due_with_interval(now_epoch, eff_batt_interval)
            {
                if is_wireless_cl
                    && !wireless_batt_enabled
                    && (self.runtime.battery_percent.is_some() || self.runtime.charging.is_some())
                {
                    self.runtime.battery_percent = None;
                    self.runtime.charging = None;
                    self.runtime.battery_error = None;
                    if let Some((icon_name, tip)) = self.verified_tray.clone() {
                        self.push_tray(&icon_name, &tip);
                        self.last_tray_key.clear();
                    }
                }
                if settings_open || idle_decision.resumed {
                    self.publish_runtime_to_ui();
                }
                self.sync_shared_wake_flags();
                return;
            }
            let battery_res = (|| -> Result<(), PollingFailure> {
                selection_res
                    .backend
                    .discover()
                    .map_err(|e| PollingFailure {
                        kind: PollingFailureKind::Discovery,
                        message: e.to_string(),
                        detected: if is_usb_present {
                            build_detected(None)
                        } else {
                            None
                        },
                    })?;
                let discovered_name = selection_res
                    .backend
                    .device_info()
                    .product_name
                    .clone()
                    .or_else(|| fallback_name.clone());
                selection_res.backend.open().map_err(|e| PollingFailure {
                    kind: PollingFailureKind::HidOpen,
                    message: e.to_string(),
                    detected: build_detected(discovered_name.clone()),
                })?;
                let before = (self.runtime.battery_percent, self.runtime.charging);
                let tel = self.telemetry_reader.read_with_interval(
                    selection_res.backend.as_mut(),
                    now_epoch,
                    eff_batt_interval,
                );
                self.runtime.battery_percent = tel.battery_percent;
                self.runtime.charging = tel.charging;
                self.runtime.battery_error = tel.battery_error;
                if (self.runtime.battery_percent, self.runtime.charging) != before {
                    if let Some((icon_name, tip)) = self.verified_tray.clone() {
                        self.push_tray(&icon_name, &tip);
                    }
                }
                Ok(())
            })();
            selection_res.backend.close();
            close_all_native_hid_output_handles();
            if let Ok(mut pending) = razer_diag_events.lock() {
                for (ev, det) in pending.drain(..) {
                    self.record_diag(&ev, det, false, None);
                }
            }
            if let Err(failure) = battery_res {
                self.handle_polling_error(&failure);
            } else {
                self.publish_runtime_to_ui();
                self.sync_shared_wake_flags();
            }
            return;
        }

        if idle_decision.resumed {
            let mut m = Map::new();
            m.insert("requestedTarget".into(), Value::from(requested_target));
            self.record_diag("mouse_queries_resumed", m, false, None);
        }

        self.verified_tray = None;

        let check_res: Result<(), PollingFailure> = (|| {
            selection_res
                .backend
                .discover()
                .map_err(|e| PollingFailure {
                    kind: PollingFailureKind::Discovery,
                    message: e.to_string(),
                    detected: if is_usb_present {
                        build_detected(None)
                    } else {
                        None
                    },
                })?;
            // Capture the discovered product identity before `open()` so a HID open
            // failure preserves which mouse was detected even if presentation latches.
            let discovered_name = selection_res
                .backend
                .device_info()
                .product_name
                .clone()
                .or_else(|| fallback_name.clone());
            let detected_identity = build_detected(discovered_name.clone());

            selection_res.backend.open().map_err(|e| PollingFailure {
                kind: PollingFailureKind::HidOpen,
                message: e.to_string(),
                detected: detected_identity.clone(),
            })?;

            self.runtime.backend = Some(selection_res.backend.id().to_string());
            self.runtime.device_name = selection_res
                .backend
                .device_info()
                .product_name
                .clone()
                .or_else(|| selection_res.backend.name().map(ToString::to_string));
            self.runtime.detected_vendor_id = Some(selected_mouse.vendor_id);
            self.runtime.detected_product_id = Some(selected_mouse.product_id);

            let new_conn = selection_res.backend.connection();
            if self.runtime.connection != new_conn {
                self.runtime.battery_percent = None;
                self.runtime.charging = None;
                self.runtime.battery_error = None;
            }
            self.runtime.connection = new_conn;
            self.runtime.turbo_supported = false;
            self.runtime.turbo_mode = None;
            self.runtime.turbo_error = None;

            let mut turbo_failed = false;
            let settings_open = self.shared.settings_window_open.load(Ordering::Relaxed);
            if supports_turbo_mode(selection_res.backend.as_ref())
                && (manage_turbo || settings_open)
            {
                let turbo_res = if manage_turbo {
                    self.turbo_automation_used = true;
                    apply_turbo_mode_with_profile(
                        selection_res.backend.as_mut(),
                        &selection,
                        self.detection_enabled,
                    )
                } else {
                    selection_res
                        .backend
                        .get_turbo_mode()
                        .map(|v| (Some(v), None))
                };
                match turbo_res {
                    Ok((state, profile_opt)) => {
                        if let Some(profile) = profile_opt {
                            if self.last_active_profile.is_some_and(|prev| prev != profile) {
                                self.idle_policy.reset();
                                self.verified_wireless_state = None;
                            }
                            self.last_active_profile = Some(profile);
                        }
                        self.runtime.turbo_mode = state;
                        self.runtime.turbo_supported = true;
                    }
                    Err(err) => {
                        turbo_failed = true;
                        let msg = err.to_string();
                        self.idle_policy.reset();
                        self.verified_wireless_state = None;
                        self.last_active_profile = None;
                        self.runtime.turbo_supported = false;
                        self.runtime.turbo_mode = None;
                        self.runtime.turbo_error = Some(msg.clone());
                        let mut m = Map::new();
                        m.insert("error".into(), Value::String(msg));
                        self.record_diag("turbo_mode_error", m, false, None);
                    }
                }
            }

            if !self.detection_enabled {
                if self.runtime.turbo_mode == Some(false) {
                    self.idle_policy.mark_verified(idle_decision.signature);
                }
                self.runtime.error = None;
                self.runtime.error_kind = None;
                return Ok(());
            }

            let mut polling_rate =
                selection_res
                    .backend
                    .get_polling_rate()
                    .map_err(|e| PollingFailure {
                        kind: PollingFailureKind::HidTransaction,
                        message: e.to_string(),
                        detected: detected_identity.clone(),
                    })?;
            let status_only = !selection_res.backend.can_write();
            let resolved = if status_only {
                crate::config::rates::ResolvedPollingRate {
                    rate: Some(polling_rate),
                    supported: true,
                    warning: None,
                }
            } else {
                resolve_supported_polling_rate(
                    requested_target,
                    selection_res.backend.is_8k_compatible(),
                )
            };
            let Some(target_rate) = resolved.rate else {
                return Err(PollingFailure {
                    kind: PollingFailureKind::HidTransaction,
                    message: resolved
                        .warning
                        .unwrap_or_else(|| format!("Invalid polling rate: {requested_target}")),
                    detected: detected_identity.clone(),
                });
            };
            if let Some(ref warn_msg) = resolved.warning {
                if self.last_rate_warning.as_deref() != Some(warn_msg.as_str()) {
                    self.shared.error_logger.log(warn_msg, true);
                }
            }
            self.last_rate_warning = resolved.warning;

            self.runtime.target_rate = target_rate;
            self.runtime.current_rate = Some(polling_rate);

            let matched_text = if let Some(ref proc_name) = selection.matched_process {
                if let Some(ref game) = matched_game {
                    format!("game {}", game.name)
                } else {
                    format!("matched {proc_name}")
                }
            } else {
                "inactive".to_string()
            };
            let mode_text = selection
                .matched_detection_mode
                .map(|m| m.label())
                .unwrap_or_else(|| {
                    if self.detection_enabled {
                        self.settings.detection_mode.label()
                    } else {
                        "detection disabled"
                    }
                });

            {
                let mut m = Map::new();
                m.insert("firstRun".into(), Value::Bool(first_run));
                m.insert(
                    "detectionEnabled".into(),
                    Value::Bool(self.detection_enabled),
                );
                m.insert("currentRate".into(), Value::from(polling_rate));
                m.insert("targetRate".into(), Value::from(target_rate));
                m.insert("requestedTarget".into(), Value::from(requested_target));
                m.insert(
                    "backend".into(),
                    Value::String(selection_res.backend.id().to_string()),
                );
                self.record_diag("polling_check", m, true, None);
            }

            if first_run {
                let active = selection.matched_process.is_some() && polling_rate == target_rate;
                let icon_name = get_polling_rate_icon_name(polling_rate, active);
                let tip = format!(
                    "Current {polling_rate} Hz; target {target_rate} Hz; {mode_text}; {matched_text}"
                );
                self.push_tray(&icon_name, &tip);
            }

            if !status_only && target_rate != polling_rate {
                {
                    let mut m = Map::new();
                    m.insert("from".into(), Value::from(polling_rate));
                    m.insert("to".into(), Value::from(target_rate));
                    m.insert(
                        "matchedProcess".into(),
                        Value::String(
                            selection
                                .matched_process
                                .clone()
                                .unwrap_or_else(|| "inactive".to_string()),
                        ),
                    );
                    m.insert(
                        "backend".into(),
                        Value::String(selection_res.backend.id().to_string()),
                    );
                    self.record_diag("polling_rate_change_requested", m, false, None);
                }

                polling_rate = selection_res
                    .backend
                    .set_polling_rate(target_rate)
                    .map_err(|e| PollingFailure {
                        kind: PollingFailureKind::HidTransaction,
                        message: e.to_string(),
                        detected: detected_identity.clone(),
                    })?;
                self.runtime.current_rate = Some(polling_rate);

                {
                    let mut m = Map::new();
                    m.insert("currentRate".into(), Value::from(polling_rate));
                    m.insert("targetRate".into(), Value::from(target_rate));
                    m.insert(
                        "backend".into(),
                        Value::String(selection_res.backend.id().to_string()),
                    );
                    self.record_diag("polling_rate_change_result", m, false, None);
                }
            }

            if should_read_battery {
                let tel = self.telemetry_reader.read_with_interval(
                    selection_res.backend.as_mut(),
                    now_epoch,
                    eff_batt_interval,
                );
                self.runtime.battery_percent = tel.battery_percent;
                self.runtime.charging = tel.charging;
                self.runtime.battery_error = tel.battery_error;
            } else if is_wireless_cl && !wireless_batt_enabled {
                self.runtime.battery_percent = None;
                self.runtime.charging = None;
                self.runtime.battery_error = None;
            }

            if turbo_failed || polling_rate != target_rate {
                self.last_check_settled = false;
            }
            if !turbo_failed
                && polling_rate == target_rate
                && (!manage_turbo || self.runtime.turbo_mode == Some(turbo_target))
            {
                self.idle_policy.mark_verified(idle_decision.signature);
                if selection_res.selected_mouse.product_id == CRAZYLIGHT_WIRELESS_PID {
                    self.last_verified_wireless_crazylight = true;
                    self.verified_wireless_state = Some(post_state_key);
                } else {
                    self.verified_wireless_state = None;
                }
            }

            if self.runtime.device_name.is_none() {
                self.runtime.battery_percent = None;
                self.runtime.charging = None;
            }

            let is_active =
                !status_only && selection.matched_process.is_some() && polling_rate == target_rate;
            let tray_key = format!(
                "{polling_rate}:{is_active}:{:?}:{:?}:{:?}:{}:{}",
                self.runtime.connection,
                self.runtime.battery_percent,
                self.runtime.charging,
                self.runtime.turbo_mode_ambiguous,
                self.runtime.queries_paused
            );
            let verified_icon = get_polling_rate_icon_name(polling_rate, is_active);
            let verified_tip = if status_only {
                format!("Current {polling_rate} Hz; automatic switching unavailable while wired")
            } else {
                format!(
                    "Current {polling_rate} Hz; target {target_rate} Hz; {mode_text}; {matched_text}"
                )
            };

            if self.last_tray_key != tray_key {
                if polling_rate != target_rate {
                    let fail_tip = format!(
                        "Failed to set target {target_rate} Hz; current {polling_rate} Hz; {mode_text}; {matched_text}"
                    );
                    self.push_tray("loading.png", &fail_tip);
                    self.last_tray_key.clear();
                } else {
                    self.push_tray(&verified_icon, &verified_tip);
                    self.last_tray_key = tray_key;
                }
            }
            self.verified_tray = if polling_rate == target_rate {
                Some((verified_icon, verified_tip))
            } else {
                None
            };

            self.last_polling_error = None;
            self.runtime.error = None;
            self.runtime.error_kind = None;
            Ok(())
        })();

        selection_res.backend.close();
        if self.last_verified_wireless_crazylight {
            close_all_native_hid_output_handles();
        }
        if let Ok(mut pending) = razer_diag_events.lock() {
            for (ev, det) in pending.drain(..) {
                self.record_diag(&ev, det, false, None);
            }
        }

        if let Err(failure) = check_res {
            self.handle_polling_error(&failure);
        } else {
            self.publish_runtime_to_ui();
            self.sync_shared_wake_flags();
        }
    }

    fn handle_polling_error(&mut self, failure: &PollingFailure) {
        self.last_check_settled = false;
        self.idle_policy.reset();
        self.verified_wireless_state = None;
        self.last_active_profile = None;
        self.force_usb_refresh = true;
        self.verified_tray = None;
        self.last_tray_key.clear();
        self.runtime.apply_polling_failure(failure);
        self.telemetry_reader.reset();

        let dedup_key = format!(
            "{}|{:?}|{}",
            failure.kind.diag_stage(),
            failure
                .detected
                .as_ref()
                .map(|d| (d.vendor_id, d.product_id)),
            failure.message
        );
        if self.last_polling_error.as_deref() != Some(dedup_key.as_str()) {
            let mut m = Map::new();
            m.insert(
                "failureKind".into(),
                Value::String(failure.kind.diag_category().to_string()),
            );
            m.insert(
                "stage".into(),
                Value::String(failure.kind.diag_stage().to_string()),
            );
            m.insert("error".into(), Value::String(failure.message.clone()));
            if let Some(dev) = &failure.detected {
                m.insert("backend".into(), Value::String(dev.backend.clone()));
                m.insert("deviceName".into(), Value::String(dev.device_name.clone()));
                m.insert("vendorId".into(), Value::from(dev.vendor_id));
                m.insert("productId".into(), Value::from(dev.product_id));
                if let Some(conn) = dev.connection {
                    m.insert(
                        "connection".into(),
                        Value::String(conn.as_str().to_string()),
                    );
                }
            }
            self.record_diag("polling_check_error", m, false, None);
            let tray_tip = if let Some(dev) = &failure.detected {
                format!(
                    "{} ({}): {}",
                    dev.device_name,
                    failure.kind.ui_status_segment(),
                    failure.message
                )
            } else {
                format!("Mouse discovery failed: {}", failure.message)
            };
            self.push_tray("loading.png", &tray_tip);
            let log_msg = if let Some(dev) = &failure.detected {
                format!(
                    "[{}] {} ({:04X}:{:04X}): {}",
                    failure.kind.diag_stage(),
                    dev.device_name,
                    dev.vendor_id,
                    dev.product_id,
                    failure.message
                )
            } else {
                format!("[{}] {}", failure.kind.diag_stage(), failure.message)
            };
            self.shared.error_logger.log(&log_msg, true);
            self.last_polling_error = Some(dedup_key);
        }
        self.publish_runtime_to_ui();
        self.sync_shared_wake_flags();
    }

    /// Gives a Logitech mouse its onboard profile back if the app switched it off.
    fn restore_onboard_profile(&mut self) {
        let hid = crate::hardware::win_hid::native_hid_platform();
        let logger = self.shared.error_logger.clone();
        let cache = Arc::clone(&self.logitech_cache);
        let result = LogitechBackend::new(hid, cache, LOGITECH_SUPERSTRIKE_RECEIVER_PID)
            .overriding_onboard_profile(false, is_g_hub_running)
            .with_logger(move |msg| logger.log(msg, false))
            .restore_onboard_profile();
        if let Err(error) = result {
            let message = format!("Could not switch the mouse's onboard profile back on: {error}");
            self.shared.error_logger.log(&message, true);
        }
    }

    fn handle_save_settings(&mut self, revision: u64, payload: SettingsSavePayload) {
        let mut settings = payload.settings.clone();
        if settings.inactive_polling_rate > 1000
            || parse_polling_rate(&settings.inactive_polling_rate.to_string()).is_none()
        {
            self.shared
                .settings_bridge
                .push(SettingsBackendUpdate::SaveCompleted {
                    revision,
                    result: SettingsSaveResult {
                        ok: false,
                        payload: None,
                        warnings: vec![
                            "Inactive polling rate must be 125, 250, 500, or 1000 Hz.".to_string()
                        ],
                    },
                });
            self.shared.invalidate_settings_window();
            return;
        }
        settings.polling_check_interval_ms =
            crate::config::app_config::clamp_polling_check_interval_ms(
                settings.polling_check_interval_ms,
            );

        let entries = match build_editor_config_entries(&payload.rules) {
            Ok(e) => e,
            Err(warnings) => {
                self.shared
                    .settings_bridge
                    .push(SettingsBackendUpdate::SaveCompleted {
                        revision,
                        result: SettingsSaveResult {
                            ok: false,
                            payload: None,
                            warnings,
                        },
                    });
                self.shared.invalidate_settings_window();
                return;
            }
        };

        let game_folders: Vec<String> = payload
            .game_folders
            .into_iter()
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty())
            .collect();
        let game_metadata = normalize_game_metadata(&payload.game_metadata);
        let autostart_changed = settings.autostart != self.settings.autostart;

        if let Err(err) = write_app_config(
            &self.shared.paths.config_ini,
            &settings,
            &entries,
            &game_folders,
            &game_metadata,
        ) {
            self.shared
                .settings_bridge
                .push(SettingsBackendUpdate::SaveCompleted {
                    revision,
                    result: SettingsSaveResult {
                        ok: false,
                        payload: None,
                        warnings: vec![err.to_string()],
                    },
                });
            self.shared.invalidate_settings_window();
            return;
        }

        let batt_polling_changed =
            settings.background_battery_polling != self.settings.background_battery_polling;
        if settings.override_onboard_profile != self.settings.override_onboard_profile {
            self.idle_policy.reset();
            if !settings.override_onboard_profile {
                self.restore_onboard_profile();
            }
        }
        self.settings = settings.clone();
        self.cached_config = None;
        self.force_usb_refresh = true;
        if batt_polling_changed {
            self.telemetry_reader.reset();
            self.verified_wireless_state = None;
            self.last_tray_key.clear();
        }
        self.sync_libraries(&settings, &game_folders, true);

        if self.updates_enabled_env && settings.automatic_update_checks {
            if self.next_auto_update_check.is_none() {
                self.next_auto_update_check = Some(Instant::now() + UPDATE_STARTUP_DELAY);
            }
        } else {
            self.next_auto_update_check = None;
        }

        if autostart_changed && !is_isolated_user_data_override() {
            if let Ok(exe) = std::env::current_exe() {
                match apply_autostart(settings.autostart, &exe) {
                    Ok(()) => self.shared.error_logger.log(
                        if settings.autostart {
                            "enabled autostart"
                        } else {
                            "disabled autostart"
                        },
                        false,
                    ),
                    Err(e) => self
                        .shared
                        .error_logger
                        .log(&format!("autostart update failed: {e}"), true),
                }
            }
        }

        let normalized_payload = SettingsSavePayload {
            settings,
            rules: entries.iter().map(EditorRule::from_entry).collect(),
            game_folders,
            game_metadata,
        };
        self.shared
            .settings_bridge
            .push(SettingsBackendUpdate::SaveCompleted {
                revision,
                result: SettingsSaveResult {
                    ok: true,
                    payload: Some(normalized_payload),
                    warnings: Vec::new(),
                },
            });
        self.shared.invalidate_settings_window();
        self.run_guarded_check(false);
    }

    fn handle_rescan_libraries(&mut self) {
        let cfg = read_app_config(&self.shared.paths.config_ini);
        let env = DiscoveryEnv::from_system();
        let libs = discover_game_libraries(
            &cfg.game_folders,
            cfg.settings.auto_detect_games,
            &env,
            &RealLibraryFs,
        );
        let scanned = scan_library_games(&libs, &RealLibraryFs);
        let cards = build_game_cards(
            &scanned,
            &cfg.entries,
            &cfg.game_metadata,
            &get_executable_icon_rgba,
        );
        if let Ok(mut g) = self.shared.libraries.lock() {
            *g = libs.clone();
        }
        if let Ok(mut g) = self.shared.scanned_games.lock() {
            *g = scanned;
        }
        self.shared
            .settings_bridge
            .push(SettingsBackendUpdate::RescanCompleted {
                libraries: libs,
                games: cards,
            });
        self.shared.invalidate_settings_window();
    }

    fn handle_pick_window(&mut self, proc_info: ProcessInfo) {
        let target = proc_info
            .executable_path
            .clone()
            .unwrap_or_else(|| proc_info.process_name.clone());
        let cfg = read_app_config(&self.shared.paths.config_ini);
        self.settings = cfg.settings.clone();
        let rate = self.settings.default_game_polling_rate;
        let line = format!("{} {rate}", format_rule_target(&target));
        let parsed = parse_process_config(&line);
        if let Some(new_entry) = parsed.entries.into_iter().next() {
            let mut entries = cfg.entries;
            if let Some(idx) = entries
                .iter()
                .position(|e| is_same_rule_target(e, &new_entry))
            {
                entries[idx] = new_entry;
            } else {
                entries.push(new_entry);
            }
            if let Err(err) = write_app_config(
                &self.shared.paths.config_ini,
                &self.settings,
                &entries,
                &cfg.game_folders,
                &cfg.game_metadata,
            ) {
                self.shared
                    .error_logger
                    .log(&format!("Pick Window save failed: {err}"), true);
                self.push_tray("loading.png", &format!("Pick Window failed: {err}"));
            } else {
                self.cached_config = None;
                self.force_usb_refresh = true;
                self.push_tray("loading.png", &format!("Added {target} at {rate} Hz"));
                self.run_guarded_check(false);
                if self.shared.settings_window_open.load(Ordering::Relaxed) {
                    let snap = self.shared.load_settings_snapshot();
                    self.shared.settings_bridge.push(
                        SettingsBackendUpdate::ExternalConfigReloaded {
                            rules: snap.rules,
                            game_metadata: snap.game_metadata,
                            libraries: snap.libraries,
                            games: snap.games,
                        },
                    );
                    self.shared.invalidate_settings_window();
                }
            }
        }
    }

    fn handle_check_updates(&mut self, manual: bool) {
        if self.scoop_managed {
            if manual {
                self.shared
                    .push_ui_notification(UiNotification::ShowMessageBox {
                    title: "Updates managed by Scoop".into(),
                    message:
                        "Exit Razer Auto Polling Rate, then run scoop update razerautopollingrate."
                            .into(),
                    is_error: false,
                });
            }
            return;
        }
        if !self.updates_enabled_env || self.update_operation != UpdateOperation::Idle {
            return;
        }
        if manual {
            self.update_operation = UpdateOperation::Checking;
            let menu = self.current_menu_state();
            if let Ok(mut m) = self.shared.tray_menu_state.lock() {
                *m = menu;
            }
        }

        let now = epoch_ms();
        let rt_source = self.runtime.source;
        let shared = Arc::clone(&self.shared);
        let current_ver = self.shared.app_display_version.clone();

        let check_res = self.update_coordinator.check(
            now,
            manual,
            !manual,
            rt_source,
            || fetch_json::<ReleaseInfo>(UPDATE_API_URL).map_err(|e| e.to_string()),
            |ts| {
                if let Ok(mut s) = shared.store.lock() {
                    let _ = s.set("updates.lastCheckedAt", &ts);
                }
            },
            |pending| {
                if let Ok(mut s) = shared.store.lock() {
                    match pending {
                        Some(rel) => {
                            let _ = s.set("updates.pendingRelease", rel);
                        }
                        None => {
                            let _ = s.delete("updates.pendingRelease");
                        }
                    }
                }
            },
            |rel| {
                shared.push_ui_notification(UiNotification::ShowUpdatePrompt {
                    release: rel.clone(),
                    current_version: current_ver.clone(),
                });
                true
            },
        );

        if manual {
            self.update_operation = UpdateOperation::Idle;
            let menu = self.current_menu_state();
            if let Ok(mut m) = self.shared.tray_menu_state.lock() {
                *m = menu;
            }
        }

        match check_res {
            Ok(UpdateCheckOutcome::Available(_)) if manual => {
                let current_ver2 = self.shared.app_display_version.clone();
                let shared2 = Arc::clone(&self.shared);
                self.update_coordinator
                    .notify_pending(rt_source, true, |rel| {
                        shared2.push_ui_notification(UiNotification::ShowUpdatePrompt {
                            release: rel.clone(),
                            current_version: current_ver2.clone(),
                        });
                        true
                    });
            }
            Ok(UpdateCheckOutcome::Current) if manual && !is_game_active(rt_source) => {
                self.shared
                    .push_ui_notification(UiNotification::ShowMessageBox {
                        title: "Razer Auto Polling Rate Update".to_string(),
                        message: format!(
                            "You are up to date.\n\nVersion {}",
                            self.shared.app_display_version
                        ),
                        is_error: false,
                    });
            }
            Err(err) => {
                self.shared.error_logger.log(
                    &format!(
                        "{} update check failed: {err}",
                        if manual { "manual" } else { "automatic" }
                    ),
                    true,
                );
                if manual && !is_game_active(rt_source) {
                    self.shared
                        .push_ui_notification(UiNotification::ShowMessageBox {
                            title: "Update Check Failed".to_string(),
                            message: format!("Could not check for updates.\n\n{err}"),
                            is_error: true,
                        });
                }
            }
            _ => {}
        }
    }

    fn handle_install_update(&mut self, release: ReleaseInfo) -> bool {
        if is_game_active(self.runtime.source) {
            return false;
        }
        let Ok(current_exe) = std::env::current_exe() else {
            return false;
        };
        let install_kind = detect_install_kind(&current_exe);
        if install_kind == InstallKind::Scoop {
            self.shared
                .push_ui_notification(UiNotification::ShowMessageBox {
                    title: "Updates managed by Scoop".into(),
                    message:
                        "Exit Razer Auto Polling Rate, then run scoop update razerautopollingrate."
                            .into(),
                    is_error: false,
                });
            return false;
        }
        let asset = match install_kind {
            InstallKind::InnoSetup | InstallKind::LegacySquirrel => select_setup_asset(&release),
            InstallKind::PortableOrScoop => select_full_package_asset(&release),
            InstallKind::Scoop => return false,
        };
        let Some(asset) = asset.cloned() else {
            let msg = format!(
                "Release {} does not contain the required Windows update package",
                release.tag_name
            );
            self.shared.error_logger.log(&msg, true);
            self.shared
                .push_ui_notification(UiNotification::ShowMessageBox {
                    title: "Update Failed".to_string(),
                    message: format!(
                        "Razer Auto Polling Rate could not install the update.\n\n{msg}"
                    ),
                    is_error: true,
                });
            return false;
        };

        self.update_operation = UpdateOperation::Downloading;
        if let Ok(mut st) = self.shared.update_progress_state.lock() {
            *st = UpdateProgressState {
                version: release.tag_name.clone(),
                status: "Preparing download…".to_string(),
                detail: String::new(),
                fraction: Some(0.0),
            };
        }
        self.shared
            .push_ui_notification(UiNotification::ShowUpdateProgress {
                version: release.tag_name.clone(),
            });

        let update_dir = std::env::temp_dir()
            .join("RazerAutoPollingRate")
            .join("updates")
            .join(&release.tag_name);
        let _ = std::fs::remove_dir_all(&update_dir);
        if let Err(err) = std::fs::create_dir_all(&update_dir) {
            self.fail_update(&err.to_string());
            return false;
        }
        let pkg_path = update_dir.join(&asset.name);

        let mut last_ui_update = Instant::now() - Duration::from_secs(1);
        let progress_arc = Arc::clone(&self.shared.update_progress_state);
        let shared_prog = Arc::clone(&self.shared);
        let dl_res = download_file(&asset.browser_download_url, &pkg_path, asset.size, |prog| {
            let is_edge = prog.downloaded_bytes == 0 || prog.fraction == Some(1.0);
            if !is_edge && last_ui_update.elapsed() < Duration::from_millis(100) {
                return;
            }
            last_ui_update = Instant::now();
            let detail = match prog.total_bytes {
                Some(tot) if tot > 0 => format!(
                    "{} of {}",
                    format_byte_count(prog.downloaded_bytes),
                    format_byte_count(tot)
                ),
                _ => String::new(),
            };
            if let Ok(mut st) = progress_arc.lock() {
                st.status = "Downloading update…".to_string();
                st.detail = detail;
                st.fraction = prog.fraction;
            }
            shared_prog.invalidate_progress_window();
        });
        if let Err(err) = dl_res {
            self.fail_update(&err.to_string());
            return false;
        }

        if let Ok(mut st) = self.shared.update_progress_state.lock() {
            st.status = "Verifying update…".to_string();
            st.fraction = Some(1.0);
        }
        self.shared.invalidate_progress_window();

        let Some(digest) = asset.digest.as_deref() else {
            let _ = std::fs::remove_file(&pkg_path);
            self.fail_update("GitHub did not provide a SHA256 digest for the update package");
            return false;
        };
        if !verify_file_digest(&pkg_path, digest) {
            let _ = std::fs::remove_file(&pkg_path);
            self.fail_update("Downloaded update failed SHA256 verification");
            return false;
        }

        self.update_operation = UpdateOperation::Installing;
        let parent_pid = std::process::id();
        let updater_log = update_dir.join("updater.log");

        let helper_args: Vec<String> = match install_kind {
            InstallKind::InnoSetup | InstallKind::LegacySquirrel => {
                if let Ok(mut st) = self.shared.update_progress_state.lock() {
                    st.status = "Starting installer…".to_string();
                }
                self.shared.invalidate_progress_window();
                vec![
                    "--apply-installer-update".to_string(),
                    "--parent-pid".to_string(),
                    parent_pid.to_string(),
                    "--installer-path".to_string(),
                    pkg_path.to_string_lossy().to_string(),
                    "--relaunch-exe".to_string(),
                    current_exe.to_string_lossy().to_string(),
                    "--log-file".to_string(),
                    updater_log.to_string_lossy().to_string(),
                ]
            }
            InstallKind::Scoop => return false,
            InstallKind::PortableOrScoop => {
                let install_dir = match current_exe.parent() {
                    Some(d) => d.to_path_buf(),
                    None => {
                        self.fail_update("Unable to determine install directory");
                        return false;
                    }
                };
                if let Err(err) = verify_install_directory_writable(&install_dir) {
                    self.fail_update(&format!("Install directory is not writable: {err}"));
                    return false;
                }
                if let Ok(mut st) = self.shared.update_progress_state.lock() {
                    st.status = "Preparing update…".to_string();
                }
                self.shared.invalidate_progress_window();

                let exe_name = current_exe
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("razerautopollingrate.exe");
                let staged_dir = match stage_update_package(
                    &pkg_path,
                    &update_dir,
                    &release.tag_name,
                    exe_name,
                    true,
                ) {
                    Ok(dir) => dir,
                    Err(err) => {
                        self.fail_update(&err.to_string());
                        return false;
                    }
                };

                if let Ok(mut st) = self.shared.update_progress_state.lock() {
                    st.status = "Restarting to apply update…".to_string();
                }
                self.shared.invalidate_progress_window();

                vec![
                    "--apply-in-place-update".to_string(),
                    "--parent-pid".to_string(),
                    parent_pid.to_string(),
                    "--staged-dir".to_string(),
                    staged_dir.to_string_lossy().to_string(),
                    "--install-dir".to_string(),
                    install_dir.to_string_lossy().to_string(),
                    "--target-exe".to_string(),
                    current_exe.to_string_lossy().to_string(),
                    "--log-file".to_string(),
                    updater_log.to_string_lossy().to_string(),
                ]
            }
        };

        let pending_cl = PendingChangelog {
            tag_name: release.tag_name.clone(),
            body: release.body.clone().unwrap_or_default(),
        };
        if let Ok(mut s) = self.shared.store.lock() {
            let _ = s.set("updates.pendingChangelog", &pending_cl);
        }

        close_all_native_hid_output_handles();
        if let Err(err) = launch_detached_native_updater(&current_exe, &update_dir, &helper_args) {
            if let Ok(mut s) = self.shared.store.lock() {
                let _ = s.delete("updates.pendingChangelog");
            }
            self.fail_update(&err.to_string());
            return false;
        }

        // Destroy non-closable progress window BEFORE quitting!
        self.shared
            .push_ui_notification(UiNotification::CloseUpdateProgress);
        self.shared.push_ui_notification(UiNotification::QuitApp);
        true
    }

    fn fail_update(&mut self, error_msg: &str) {
        self.update_operation = UpdateOperation::Idle;
        self.shared
            .push_ui_notification(UiNotification::CloseUpdateProgress);
        self.shared
            .error_logger
            .log(&format!("update install failed: {error_msg}"), true);
        self.shared
            .push_ui_notification(UiNotification::ShowMessageBox {
                title: "Update Failed".to_string(),
                message: format!(
                    "Razer Auto Polling Rate could not install the update.\n\n{error_msg}"
                ),
                is_error: true,
            });
    }

    fn compute_next_wait(&self) -> Option<Duration> {
        let mut deadline: Option<Duration> = None;

        // 1. Update check schedule
        if let Some(next_upd) = self.next_auto_update_check {
            let rem = next_upd.saturating_duration_since(Instant::now());
            deadline = Some(deadline.map_or(rem, |d| d.min(rem)));
        }

        if !self.active_scans.is_empty() {
            return deadline;
        }

        // 2. Short one-shot post-transition settle re-check after WinEvent focus changes
        if let Some(settle) = self.foreground_settle_deadline {
            let rem = settle.saturating_duration_since(Instant::now());
            deadline = Some(deadline.map_or(rem, |d| d.min(rem)));
        }

        // 3. Polling / recovery schedule (zero periodic watchdogs on wireless CrazyLight!)
        let interval = self
            .settings
            .polling_check_interval_ms
            .max(crate::config::app_config::MIN_POLLING_CHECK_INTERVAL_MS);
        let needs_running_poll = self.has_running_mode_rules
            || self.settings.diagnostic_logging
            || self.settings.detection_mode != DetectionMode::Foreground;
        let display_or_session_inactive = self.session_locked || self.display_off;

        let poll_wait: Option<Duration> = if !self.detection_enabled && !self.turbo_automation_used
        {
            None
        } else if display_or_session_inactive {
            // Screen locked or display off: the transition check already applied the inactive
            // rate, so no backend (Razer included) is rechecked until unlock / display-on.
            // Only an unsettled transition check gets a bounded retry.
            self.inactive_screen_checks
                .next_wait(Duration::from_millis(interval))
        } else if self.idle_policy.is_paused() {
            // Wireless CrazyLight idle: zero periodic wakeups unless in the brief 1.5s miss-grace
            // window or running-process/diagnostic polling is explicitly configured.
            if self.foreground_cache.is_in_miss_grace() {
                Some(FOREGROUND_MISS_RECHECK_INTERVAL)
            } else if needs_running_poll {
                Some(Duration::from_millis(interval))
            } else {
                None
            }
        } else if self.last_verified_wireless_crazylight && !needs_running_poll {
            // Verified active wireless CrazyLight in pure foreground mode: sleep until the
            // earliest of idle-pause boundary (10s after last input, when Raw Input monitoring
            // is ready) or relaxed battery refresh.
            let now_mono = monotonic_ms(self.shared.start_instant);
            let now_epoch = epoch_ms();
            let (monitor_ready, last_input) = self
                .activity_tracker
                .lock()
                .ok()
                .map(|t| {
                    let last = t
                        .selected_mouse()
                        .map(|m| t.get_last_activity(Some(m)))
                        .unwrap_or(0);
                    (t.is_monitoring_ready(), last)
                })
                .unwrap_or((false, 0));
            let remaining_until_idle_ms = self
                .idle_policy
                .remaining_until_idle_ms(last_input, now_mono);
            let remaining_until_battery_ms =
                self.telemetry_reader.remaining_until_due_ms_with_interval(
                    now_epoch,
                    self.wireless_battery_interval_ms(),
                );
            compute_verified_wireless_wait(&WirelessWaitInput {
                monitor_ready,
                remaining_until_idle_ms,
                battery_polling_enabled: self.wireless_battery_polling_enabled(),
                remaining_until_battery_ms,
                in_miss_grace: self.foreground_cache.is_in_miss_grace(),
            })
        } else {
            // Razer continuous verification (Synapse drift protection), wired CrazyLight,
            // running-process mode, diagnostic logging, or error recovery.
            Some(Duration::from_millis(interval))
        };

        if let Some(pw) = poll_wait {
            deadline = Some(deadline.map_or(pw, |d| d.min(pw)));
        }
        deadline
    }

    fn settle_check_needed(&self) -> bool {
        if self.session_locked || self.display_off {
            return false;
        }
        if self.foreground_cache.is_in_miss_grace() {
            return true;
        }
        let observed = get_foreground_process_snapshot();
        let current_key = foreground_key(observed.as_ref());
        self.last_foreground_key.as_deref() != Some(current_key.as_str())
    }

    fn wireless_timeout_needs_check(&self) -> bool {
        if self.session_locked || self.display_off || self.idle_policy.is_paused() {
            return self.foreground_cache.is_in_miss_grace()
                && !(self.session_locked || self.display_off);
        }
        let now_mono = monotonic_ms(self.shared.start_instant);
        let now_epoch = epoch_ms();
        let (monitor_ready, last_input) = self
            .activity_tracker
            .lock()
            .ok()
            .map(|t| {
                let last = t
                    .selected_mouse()
                    .map(|m| t.get_last_activity(Some(m)))
                    .unwrap_or(0);
                (t.is_monitoring_ready(), last)
            })
            .unwrap_or((false, 0));
        wireless_timeout_should_check(&WirelessWaitInput {
            monitor_ready,
            remaining_until_idle_ms: self
                .idle_policy
                .remaining_until_idle_ms(last_input, now_mono),
            battery_polling_enabled: self.wireless_battery_polling_enabled(),
            remaining_until_battery_ms: self.telemetry_reader.remaining_until_due_ms_with_interval(
                now_epoch,
                self.wireless_battery_interval_ms(),
            ),
            in_miss_grace: self.foreground_cache.is_in_miss_grace(),
        })
    }

    /// Makes the next check read everything from the mouse again.
    fn forget_mouse_state(&mut self) {
        self.inactive_screen_checks.reset();
        self.idle_policy.reset();
        self.verified_wireless_state = None;
        self.last_active_profile = None;
        self.foreground_cache.clear();
        self.force_usb_refresh = true;
    }

    /// Cancels running scans and waits for them, so that they don't overlap the final check.
    fn stop_scans(&mut self) {
        for cancel in &self.active_scans {
            cancel.cancel();
        }
        let deadline = Instant::now() + SCAN_STOP_TIMEOUT;
        while !self.active_scans.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            for cmd in self.shared.worker_signal.drain_or_wait(Some(left)) {
                if matches!(cmd, WorkerCommand::ScanEnded) {
                    self.active_scans.pop();
                }
            }
        }
    }

    fn run_loop(mut self) {
        // Initial startup check
        self.run_guarded_check(true);

        loop {
            let wait_dur = self.compute_next_wait();
            let cmds = self.shared.worker_signal.drain_or_wait(wait_dur);

            let timed_out = cmds.is_empty();
            let mut need_check = false;
            let mut should_exit = false;

            if let Some(settle) = self.foreground_settle_deadline {
                if Instant::now() >= settle {
                    self.foreground_settle_deadline = None;
                    if self.settle_check_needed() {
                        need_check = true;
                    }
                }
            }

            if timed_out && (self.session_locked || self.display_off) {
                if self.inactive_screen_checks.retry_pending() {
                    need_check = true;
                }
            } else if timed_out {
                let needs_running_poll = self.has_running_mode_rules
                    || self.settings.diagnostic_logging
                    || self.settings.detection_mode != DetectionMode::Foreground;
                let pure_event_wireless =
                    self.last_verified_wireless_crazylight && !needs_running_poll;
                if pure_event_wireless || (self.idle_policy.is_paused() && !needs_running_poll) {
                    if self.wireless_timeout_needs_check() {
                        need_check = true;
                    }
                } else {
                    need_check = true;
                }
            }

            for cmd in cmds {
                match cmd {
                    WorkerCommand::ForegroundChanged {
                        event_hwnd,
                        is_foreground_event,
                    } => {
                        if !(self.session_locked || self.display_off) {
                            self.pending_foreground_event = Some((event_hwnd, is_foreground_event));
                            need_check = true;
                        }
                    }
                    WorkerCommand::DeviceChanged => {
                        self.inactive_screen_checks.reset();
                        self.idle_policy.reset();
                        self.force_usb_refresh = true;
                        self.verified_wireless_state = None;
                        self.last_active_profile = None;
                        need_check = true;
                    }
                    WorkerCommand::SessionLocked(locked) => {
                        if self.session_locked != locked {
                            let was_inactive = self.session_locked || self.display_off;
                            self.session_locked = locked;
                            if was_inactive != (self.session_locked || self.display_off) {
                                self.inactive_screen_checks.reset();
                            }
                            if !locked {
                                self.foreground_cache.clear();
                                self.force_usb_refresh = true;
                            } else {
                                self.foreground_settle_deadline = None;
                            }
                            need_check = true;
                        }
                    }
                    WorkerCommand::DisplayOff(off) => {
                        if self.display_off != off {
                            let was_inactive = self.session_locked || self.display_off;
                            self.display_off = off;
                            if was_inactive != (self.session_locked || self.display_off) {
                                self.inactive_screen_checks.reset();
                            }
                            if !off {
                                self.foreground_cache.clear();
                                self.force_usb_refresh = true;
                            } else {
                                self.foreground_settle_deadline = None;
                            }
                            need_check = true;
                        }
                    }
                    WorkerCommand::SystemSuspending => {
                        close_all_native_hid_output_handles();
                    }
                    WorkerCommand::SystemResumed => {
                        self.forget_mouse_state();
                        need_check = true;
                    }
                    WorkerCommand::ScanStarted { ready, cancel } => {
                        self.active_scans.push(cancel);
                        close_all_native_hid_output_handles();
                        let _ = ready.send(());
                    }
                    WorkerCommand::ScanEnded => {
                        self.active_scans.pop();
                        if self.active_scans.is_empty() {
                            self.forget_mouse_state();
                            need_check = true;
                        }
                    }
                    WorkerCommand::RawMouse(ev) => match ev {
                        RawMouseEvent::Mouse { identity, .. } => {
                            // Activity timestamp was already recorded on the UI thread before waking us.
                            if let Some(id) = identity {
                                if self
                                    .verified_wireless_state
                                    .as_ref()
                                    .and_then(|s| s.selected_mouse.as_ref())
                                    .is_some_and(|cached| !cached.same_known_mouse(&id))
                                {
                                    self.force_usb_refresh = true;
                                    self.verified_wireless_state = None;
                                }
                            }
                            need_check = true;
                        }
                        RawMouseEvent::DeviceChange => {
                            let now_mono = monotonic_ms(self.shared.start_instant);
                            let _ = self
                                .activity_tracker
                                .lock()
                                .map(|mut t| t.handle_raw_event(&ev, now_mono));
                            self.inactive_screen_checks.reset();
                            self.idle_policy.reset();
                            self.force_usb_refresh = true;
                            self.verified_wireless_state = None;
                            self.last_active_profile = None;
                            need_check = true;
                        }
                        RawMouseEvent::Ready | RawMouseEvent::InputHeartbeat { .. } => {
                            let now_mono = monotonic_ms(self.shared.start_instant);
                            let trigger = self
                                .activity_tracker
                                .lock()
                                .map(|mut t| t.handle_raw_event(&ev, now_mono))
                                .unwrap_or(false);
                            if trigger {
                                need_check = true;
                            }
                        }
                    },
                    WorkerCommand::ToggleDetection(enabled) => {
                        self.detection_enabled = enabled;
                        self.force_usb_refresh = true;
                        if !enabled {
                            self.restore_onboard_profile();
                        }
                        need_check = true;
                    }
                    WorkerCommand::SettingsWindowOpen(open) => {
                        if open {
                            self.force_usb_refresh = true;
                            need_check = true;
                        } else if !self.settings.background_battery_polling
                            && self.runtime.connection == Some(ConnectionKind::Wireless)
                        {
                            self.runtime.battery_percent = None;
                            self.runtime.charging = None;
                            self.runtime.battery_error = None;
                            self.telemetry_reader.reset();
                            if let Some((icon_name, tip)) = self.verified_tray.clone() {
                                self.push_tray(&icon_name, &tip);
                                self.last_tray_key.clear();
                            }
                        }
                    }
                    WorkerCommand::SaveSettings { revision, payload } => {
                        self.handle_save_settings(revision, payload);
                        need_check = false; // already checked inside handle_save_settings
                    }
                    WorkerCommand::RescanLibraries => {
                        self.handle_rescan_libraries();
                    }
                    WorkerCommand::PickWindowCaptured(proc_info) => {
                        self.handle_pick_window(proc_info);
                        need_check = false;
                    }
                    WorkerCommand::CheckUpdates { manual } => {
                        self.handle_check_updates(manual);
                    }
                    WorkerCommand::PromptAnswered { release, install } => {
                        if install && self.handle_install_update(release) {
                            should_exit = true;
                            break;
                        }
                    }
                    WorkerCommand::Shutdown => {
                        should_exit = true;
                        break;
                    }
                }
            }

            if should_exit {
                break;
            }

            if let Some(next_upd) = self.next_auto_update_check {
                if Instant::now() >= next_upd {
                    self.next_auto_update_check = Some(Instant::now() + UPDATE_POLL_INTERVAL);
                    self.handle_check_updates(false);
                }
            }

            if need_check {
                self.run_guarded_check(false);
            }
        }

        self.stop_scans();
        // Clean shutdown: reset idle policy and turn CrazyLight Turbo Mode off if used!
        self.idle_policy.reset();
        if self.turbo_automation_used {
            self.detection_enabled = false;
            self.check_polling_rate(false);
        }
        self.restore_onboard_profile();
        close_all_native_hid_output_handles();
        self.diagnostic_logger
            .stop(Timestamp::now(), "app quitting");
    }
}

/// Starts the full native Windows application (daemon message window, tray icon,
/// Raw Input monitor, `SetWinEventHook`, F3 Pick Window hotkey, on-demand egui windows,
/// and event-driven backend worker thread).
#[cfg(windows)]
pub fn run_native_app() -> i32 {
    use std::cell::RefCell;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
    use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Power::{
        RegisterPowerSettingNotification, UnregisterPowerSettingNotification, HPOWERNOTIFY,
        POWERBROADCAST_SETTING,
    };
    use windows::Win32::System::RemoteDesktop::{
        WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
    };
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetSystemMetrics, PostQuitMessage, RegisterClassExW, RegisterDeviceNotificationW,
        TranslateMessage, UnregisterDeviceNotification, DBT_DEVICEARRIVAL,
        DBT_DEVICEREMOVECOMPLETE, DBT_DEVTYP_DEVICEINTERFACE, DEVICE_NOTIFY_WINDOW_HANDLE,
        DEV_BROADCAST_DEVICEINTERFACE_W, HDEVNOTIFY, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND,
        PBT_POWERSETTINGCHANGE, REGISTER_NOTIFICATION_FLAGS, SM_CXSMICON, WM_DEVICECHANGE,
        WM_HOTKEY, WM_INPUT, WM_INPUT_DEVICE_CHANGE, WM_LBUTTONUP, WM_POWERBROADCAST, WM_RBUTTONUP,
        WM_WTSSESSION_CHANGE, WNDCLASSEXW, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
    };

    const GUID_CONSOLE_DISPLAY_STATE: GUID =
        GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);

    use crate::hardware::raw_input::{handle_wm_input, register_raw_mouse_input};
    use crate::hardware::win_hid::native_hid_platform;
    use crate::platform::hotkey::{
        register_pick_window_f3, unregister_pick_window_f3, HOTKEY_ID_PICK_WINDOW,
    };
    use crate::platform::windows_version::windows_build;
    use crate::process::win_events::ForegroundEventHook;
    use crate::tray::icons::create_hicon_from_bgra;
    use crate::tray::shell_tray::win32_tray::{
        register_taskbar_created_msg, show_tray_context_menu, ShellTrayIcon, WM_TRAY_ICON,
    };
    use crate::tray::shell_tray::{
        MENU_ID_CHECK_UPDATES, MENU_ID_EXIT, MENU_ID_PICK_WINDOW, MENU_ID_SETTINGS,
        MENU_ID_TOGGLE_ENABLED,
    };
    use crate::ui::scan_view::ScanServices;
    use crate::ui::settings_window::SettingsWindowContent;
    use crate::ui::update_windows::{
        UpdateChangelogContent, UpdateProgressContent, UpdatePromptContent,
    };
    use crate::ui::win32_host::win32_impl::{
        create_egui_window, destroy_egui_window, focus_existing_window,
    };
    use crate::ui::win32_host::WindowConfig;

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let paths = AppPaths::resolve_default();
    let error_logger = ErrorLogger::new(&paths.error_log);

    // Load persisted config.json BEFORE any migration or window creation (never wipe on error).
    let store = match PersistentStore::load(&paths.store_json) {
        Ok(s) => s,
        Err(err) => {
            error_logger.log(
                &format!("Unable to initialize persisted settings: {err}"),
                true,
            );
            show_message_box(
                "Razer Auto Polling Rate",
                &format!("Unable to initialize persisted settings:\n\n{err}"),
                true,
            );
            return 1;
        }
    };

    if store.recovered_from_backup() {
        error_logger.log("Recovered persisted config.json from backup", false);
    }
    if let Err(err) = store.ensure_backup() {
        error_logger.log(&format!("Unable to seed config.json backup: {err}"), true);
    }
    if let Err(err) = ensure_config_file(&paths, &store, &mut |w| error_logger.log(w, true)) {
        error_logger.log(&format!("Failed to ensure config.ini: {err}"), true);
        show_message_box(
            "Razer Auto Polling Rate",
            &format!("Unable to initialize polling settings:\n\n{err}"),
            true,
        );
        return 1;
    }
    let initial_cfg = match crate::config::app_config::try_read_app_config(&paths.config_ini) {
        Ok(config) => config,
        Err(err) => {
            error_logger.log(&format!("Unable to read config.ini: {err}"), true);
            show_message_box(
                "Razer Auto Polling Rate",
                &format!("Unable to read polling settings:\n\n{err}"),
                true,
            );
            return 1;
        }
    };
    if let Err(err) = crate::config::app_config::ensure_config_backup(&paths.config_ini) {
        error_logger.log(&format!("Unable to seed config.ini backup: {err}"), true);
    }
    for w in &initial_cfg.warnings {
        error_logger.log(w, true);
    }

    // Apply autostart on startup (native Win32 Registry), skipping isolated test/benchmark overrides
    if !is_isolated_user_data_override() {
        if let Ok(exe) = std::env::current_exe() {
            match apply_autostart(initial_cfg.settings.autostart, &exe) {
                Ok(()) => error_logger.log(
                    if initial_cfg.settings.autostart {
                        "enabled autostart"
                    } else {
                        "disabled autostart"
                    },
                    false,
                ),
                Err(e) => error_logger.log(&format!("autostart update failed: {e}"), true),
            }
        }
    }

    let app_display_version = current_app_display_version();
    let worker_signal = Arc::new(WorkerSignal::new());

    let shared = Arc::new(SharedAppRuntime {
        paths: paths.clone(),
        app_display_version: app_display_version.clone(),
        start_instant: Instant::now(),
        error_logger: error_logger.clone(),
        settings_bridge: Arc::new(SettingsSharedBridge::new()),
        runtime_snapshot: Mutex::new(RuntimeStatus::default()),
        tray_menu_state: Mutex::new(TrayMenuState::default()),
        update_progress_state: Arc::new(Mutex::new(UpdateProgressState {
            version: String::new(),
            status: "Preparing download…".to_string(),
            detail: String::new(),
            fraction: Some(0.0),
        })),
        ui_events: Mutex::new(Vec::new()),
        store: Mutex::new(store),
        libraries: Mutex::new(Vec::new()),
        scanned_games: Mutex::new(Vec::new()),
        activity_tracker: Arc::new(Mutex::new(MouseActivityTracker::new())),
        settings_window_open: AtomicBool::new(false),
        picking_window: AtomicBool::new(false),
        worker_wants_mouse_wake: AtomicBool::new(true),
        session_or_display_inactive: AtomicBool::new(false),
        last_moved_mouse: Arc::new(Mutex::new(None)),
        worker_signal: Arc::clone(&worker_signal),
        ui_hwnd: Mutex::new(0),
        settings_hwnd: Mutex::new(0),
        progress_hwnd: Mutex::new(0),
    });

    // Check if post-update What's New changelog should be shown
    {
        let pending_cl: Option<PendingChangelog> = shared
            .store
            .lock()
            .ok()
            .and_then(|s| s.get("updates.pendingChangelog"));
        if should_show_installed_changelog(pending_cl.as_ref(), &app_display_version) {
            let shared_cl = Arc::clone(&shared);
            let pending = pending_cl.expect("checked some");
            std::thread::spawn(move || {
                let recent =
                    fetch_json::<Vec<ReleaseInfo>>(UPDATE_RELEASES_URL).unwrap_or_default();
                let entries = build_recent_changelog_entries(&recent, Some(&pending), 5);
                if let Ok(mut s) = shared_cl.store.lock() {
                    let _ = s.delete("updates.pendingChangelog");
                }
                shared_cl.push_ui_notification(UiNotification::ShowUpdateChangelog {
                    releases: entries,
                });
            });
        }
    }

    struct DaemonUiState {
        shared: Arc<SharedAppRuntime>,
        tray: Option<ShellTrayIcon>,
        icon_cache: TrayIconBitmapCache,
        raw_filter: RawMouseFilter,
        taskbar_created_msg: u32,
        settings_hwnd: Option<HWND>,
        prompt_hwnd: Option<HWND>,
        progress_hwnd: Option<HWND>,
        changelog_hwnd: Option<HWND>,
        dev_notify: HDEVNOTIFY,
        power_notify: Option<HPOWERNOTIFY>,
        wts_registered: bool,
    }

    thread_local! {
        static DAEMON_STATE: RefCell<Option<DaemonUiState>> = const { RefCell::new(None) };
    }

    fn build_tray_hicon(
        cache: &TrayIconBitmapCache,
        icon_name: &str,
        rate_for_battery: Option<u32>,
        battery_percent: Option<u8>,
        charging: Option<bool>,
        has_device: bool,
    ) -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
        let icon_px = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32;
        let scale = if icon_px >= 28 { 2 } else { 1 };
        let bm = if let (Some(rate), true) = (
            rate_for_battery,
            has_device && (battery_percent.is_some() || charging == Some(true)),
        ) {
            cache
                .get_or_render_battery(
                    rate,
                    battery_percent,
                    charging == Some(true),
                    scale,
                    PixelFormat::Bgra,
                )
                .ok()?
        } else if let Some(rate) = rate_for_battery {
            load_colorized_rate_icon(rate, PixelFormat::Bgra).ok()?
        } else {
            load_loading_icon(PixelFormat::Bgra).ok()?
        };
        let _ = icon_name;
        create_hicon_from_bgra(&bm).ok()
    }

    fn with_tray_no_borrow(mut f: impl FnMut(&mut ShellTrayIcon)) {
        let tray_opt = DAEMON_STATE.with(|slot| {
            slot.try_borrow_mut()
                .ok()
                .and_then(|mut b| b.as_mut().and_then(|st| st.tray.take()))
        });
        if let Some(mut tray) = tray_opt {
            f(&mut tray);
            DAEMON_STATE.with(|slot| {
                if let Ok(mut b) = slot.try_borrow_mut() {
                    if let Some(st) = b.as_mut() {
                        st.tray = Some(tray);
                        return;
                    }
                }
                tray.remove();
            });
        }
    }

    fn open_settings_window() {
        let existing_or_shared = DAEMON_STATE.with(|slot| {
            let Ok(b) = slot.try_borrow() else {
                return None;
            };
            let st = b.as_ref()?;
            Some((st.settings_hwnd, Arc::clone(&st.shared)))
        });
        let Some((existing_hwnd, shared)) = existing_or_shared else {
            return;
        };
        if let Some(hwnd) = existing_hwnd {
            focus_existing_window(hwnd, false);
            return;
        }

        let snapshot = shared.load_settings_snapshot();
        let shared_cb = Arc::clone(&shared);
        let bridge = Arc::clone(&shared.settings_bridge);
        let cfg_path = shared.paths.config_ini.clone();
        let logs_dir = shared.paths.diagnostic_logs_dir.clone();

        let shared_scan = Arc::clone(&shared);
        let scan_services = ScanServices {
            hid: native_hid_platform(),
            post_worker: Arc::new(move |cmd| shared_scan.post_worker(cmd)),
            last_moved: Arc::clone(&shared.last_moved_mouse),
            app_version: shared.app_display_version.clone(),
            windows_build: windows_build(),
        };
        let content = SettingsWindowContent::new(
            snapshot,
            bridge,
            cfg_path,
            logs_dir,
            scan_services,
            move |act| match act {
                SettingsUiAction::Save { revision, payload } => {
                    shared_cb.post_worker(WorkerCommand::SaveSettings { revision, payload });
                }
                SettingsUiAction::RescanLibraries => {
                    shared_cb.post_worker(WorkerCommand::RescanLibraries);
                }
                SettingsUiAction::CheckForUpdates => {
                    shared_cb.post_worker(WorkerCommand::CheckUpdates { manual: true });
                }
                SettingsUiAction::OpenConfigIni | SettingsUiAction::OpenDiagnosticLogs => {}
                SettingsUiAction::WindowClosed => {
                    shared_cb
                        .settings_window_open
                        .store(false, Ordering::Relaxed);
                    if let Ok(mut h) = shared_cb.settings_hwnd.lock() {
                        *h = 0;
                    }
                    shared_cb.post_worker(WorkerCommand::SettingsWindowOpen(false));
                    DAEMON_STATE.with(|slot| {
                        if let Ok(mut b) = slot.try_borrow_mut() {
                            if let Some(ref mut d) = *b {
                                d.settings_hwnd = None;
                            }
                        }
                    });
                }
            },
        );

        let cfg = WindowConfig {
            title: "Razer Auto Polling Rate Settings".to_string(),
            width: 1120,
            height: 760,
            min_width: Some(900),
            min_height: Some(620),
            resizable: true,
            minimizable: true,
            maximizable: true,
            closable: true,
            always_on_top: false,
        };
        if let Ok(hwnd) = create_egui_window(cfg, Box::new(content)) {
            DAEMON_STATE.with(|slot| {
                if let Ok(mut b) = slot.try_borrow_mut() {
                    if let Some(st) = b.as_mut() {
                        st.settings_hwnd = Some(hwnd);
                    }
                }
            });
            shared.settings_window_open.store(true, Ordering::Relaxed);
            if let Ok(mut h) = shared.settings_hwnd.lock() {
                *h = hwnd.0 as isize;
            }
            shared.post_worker(WorkerCommand::SettingsWindowOpen(true));
        }
    }

    fn process_ui_notifications(daemon_hwnd: HWND) {
        let Some(shared) = DAEMON_STATE.with(|slot| {
            slot.try_borrow()
                .ok()
                .and_then(|b| b.as_ref().map(|st| Arc::clone(&st.shared)))
        }) else {
            return;
        };

        let events = shared
            .ui_events
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();

        for ev in events {
            match ev {
                UiNotification::UpdateTray {
                    icon_name,
                    tooltip,
                    rate_for_battery,
                    battery_percent,
                    charging,
                    has_device,
                    menu: _,
                } => {
                    let hicon = DAEMON_STATE.with(|slot| {
                        slot.try_borrow().ok().and_then(|b| {
                            b.as_ref().and_then(|st| {
                                build_tray_hicon(
                                    &st.icon_cache,
                                    &icon_name,
                                    rate_for_battery,
                                    battery_percent,
                                    charging,
                                    has_device,
                                )
                            })
                        })
                    });
                    with_tray_no_borrow(|tray| tray.update(hicon, &tooltip));
                }
                UiNotification::ShowUpdatePrompt {
                    release,
                    current_version,
                } => {
                    let existing = DAEMON_STATE.with(|slot| {
                        slot.try_borrow()
                            .ok()
                            .and_then(|b| b.as_ref().and_then(|st| st.prompt_hwnd))
                    });
                    if let Some(hwnd) = existing {
                        focus_existing_window(hwnd, true);
                        continue;
                    }
                    let shared_cb = Arc::clone(&shared);
                    let rel_clone = release.clone();
                    let content = UpdatePromptContent::new(
                        release.tag_name.clone(),
                        current_version,
                        move |install| {
                            DAEMON_STATE.with(|slot| {
                                if let Ok(mut b) = slot.try_borrow_mut() {
                                    if let Some(ref mut d) = *b {
                                        d.prompt_hwnd = None;
                                    }
                                }
                            });
                            shared_cb.post_worker(WorkerCommand::PromptAnswered {
                                release: rel_clone,
                                install,
                            });
                        },
                    );
                    let cfg = WindowConfig {
                        title: "Razer Auto Polling Rate Update".to_string(),
                        width: 440,
                        height: 230,
                        min_width: None,
                        min_height: None,
                        resizable: false,
                        minimizable: false,
                        maximizable: false,
                        closable: true,
                        always_on_top: true,
                    };
                    if let Ok(hwnd) = create_egui_window(cfg, Box::new(content)) {
                        DAEMON_STATE.with(|slot| {
                            if let Ok(mut b) = slot.try_borrow_mut() {
                                if let Some(st) = b.as_mut() {
                                    st.prompt_hwnd = Some(hwnd);
                                }
                            }
                        });
                    }
                }
                UiNotification::ShowUpdateProgress { version: _ } => {
                    let already_open = DAEMON_STATE.with(|slot| {
                        slot.try_borrow()
                            .ok()
                            .and_then(|b| b.as_ref().map(|st| st.progress_hwnd.is_some()))
                            .unwrap_or(false)
                    });
                    if already_open {
                        continue;
                    }
                    let content =
                        UpdateProgressContent::new(Arc::clone(&shared.update_progress_state));
                    let cfg = WindowConfig {
                        title: "Razer Auto Polling Rate Update".to_string(),
                        width: 420,
                        height: 176,
                        min_width: None,
                        min_height: None,
                        resizable: false,
                        minimizable: false,
                        maximizable: false,
                        closable: false,
                        always_on_top: false,
                    };
                    if let Ok(hwnd) = create_egui_window(cfg, Box::new(content)) {
                        DAEMON_STATE.with(|slot| {
                            if let Ok(mut b) = slot.try_borrow_mut() {
                                if let Some(st) = b.as_mut() {
                                    st.progress_hwnd = Some(hwnd);
                                }
                            }
                        });
                        if let Ok(mut h) = shared.progress_hwnd.lock() {
                            *h = hwnd.0 as isize;
                        }
                    }
                }
                UiNotification::CloseUpdateProgress => {
                    let progress_hwnd = DAEMON_STATE.with(|slot| {
                        slot.try_borrow_mut()
                            .ok()
                            .and_then(|mut b| b.as_mut().and_then(|st| st.progress_hwnd.take()))
                    });
                    if let Some(hwnd) = progress_hwnd {
                        if let Ok(mut h) = shared.progress_hwnd.lock() {
                            *h = 0;
                        }
                        destroy_egui_window(hwnd);
                    }
                }
                UiNotification::ShowUpdateChangelog { releases } => {
                    let existing = DAEMON_STATE.with(|slot| {
                        slot.try_borrow()
                            .ok()
                            .and_then(|b| b.as_ref().and_then(|st| st.changelog_hwnd))
                    });
                    if let Some(hwnd) = existing {
                        focus_existing_window(hwnd, false);
                        continue;
                    }
                    let content = UpdateChangelogContent::new(releases, || {
                        DAEMON_STATE.with(|slot| {
                            if let Ok(mut b) = slot.try_borrow_mut() {
                                if let Some(ref mut d) = *b {
                                    d.changelog_hwnd = None;
                                }
                            }
                        });
                    });
                    let cfg = WindowConfig {
                        title: format!("What's New - {}", shared.app_display_version),
                        width: 580,
                        height: 620,
                        min_width: Some(460),
                        min_height: Some(320),
                        resizable: true,
                        minimizable: true,
                        maximizable: true,
                        closable: true,
                        always_on_top: false,
                    };
                    if let Ok(hwnd) = create_egui_window(cfg, Box::new(content)) {
                        DAEMON_STATE.with(|slot| {
                            if let Ok(mut b) = slot.try_borrow_mut() {
                                if let Some(st) = b.as_mut() {
                                    st.changelog_hwnd = Some(hwnd);
                                }
                            }
                        });
                    }
                }
                UiNotification::ShowMessageBox {
                    title,
                    message,
                    is_error,
                } => {
                    show_message_box(&title, &message, is_error);
                }
                UiNotification::QuitApp => {
                    let (progress_h, settings_h, prompt_h, changelog_h) =
                        DAEMON_STATE.with(|slot| {
                            if let Ok(mut b) = slot.try_borrow_mut() {
                                if let Some(st) = b.as_mut() {
                                    return (
                                        st.progress_hwnd.take(),
                                        st.settings_hwnd.take(),
                                        st.prompt_hwnd.take(),
                                        st.changelog_hwnd.take(),
                                    );
                                }
                            }
                            (None, None, None, None)
                        });
                    if let Some(hwnd) = progress_h {
                        destroy_egui_window(hwnd);
                    }
                    if let Some(hwnd) = settings_h {
                        destroy_egui_window(hwnd);
                    }
                    if let Some(hwnd) = prompt_h {
                        destroy_egui_window(hwnd);
                    }
                    if let Some(hwnd) = changelog_h {
                        destroy_egui_window(hwnd);
                    }
                    with_tray_no_borrow(|tray| tray.remove());
                    unregister_pick_window_f3(daemon_hwnd);
                    unsafe {
                        PostQuitMessage(0);
                    }
                }
            }
        }
    }

    unsafe extern "system" fn daemon_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let taskbar_created_msg = DAEMON_STATE.with(|slot| {
            slot.try_borrow()
                .ok()
                .and_then(|b| b.as_ref().map(|st| st.taskbar_created_msg))
                .unwrap_or(0)
        });
        if taskbar_created_msg != 0 && msg == taskbar_created_msg {
            with_tray_no_borrow(|tray| {
                let _ = tray.add_to_shell();
            });
            return LRESULT(0);
        }

        match msg {
            WM_APP_BACKEND_NOTIFY => {
                process_ui_notifications(hwnd);
                LRESULT(0)
            }
            WM_INPUT => {
                let maybe_post = DAEMON_STATE.with(|slot| {
                    let mut b = slot.try_borrow_mut().ok()?;
                    let st = b.as_mut()?;
                    let now_ms = monotonic_ms(st.shared.start_instant);
                    let ev = handle_wm_input(lparam, &mut st.raw_filter, now_ms)?;
                    // Such an event comes about once a second at most, not for every packet.
                    if let RawMouseEvent::Mouse { device_path, .. }
                    | RawMouseEvent::InputHeartbeat { device_path, .. } = &ev
                    {
                        if let Ok(mut last) = st.shared.last_moved_mouse.lock() {
                            if last.as_ref() != Some(device_path) {
                                *last = Some(device_path.clone());
                            }
                        }
                    }
                    let (raw_triggered, mouse_changed, was_suppressed) =
                        if let Ok(mut tracker) = st.shared.activity_tracker.lock() {
                            let prev_gen = tracker.selection_generation();
                            let was_suppressed = match &ev {
                                RawMouseEvent::Mouse {
                                    identity: Some(id), ..
                                } => tracker.is_presentation_suppressed(id),
                                _ => false,
                            };
                            let triggered = tracker.handle_raw_event(&ev, now_ms);
                            let changed = tracker.selection_generation() != prev_gen;
                            (triggered, changed, was_suppressed)
                        } else {
                            (false, false, false)
                        };
                    let screen_inactive = st
                        .shared
                        .session_or_display_inactive
                        .load(Ordering::Relaxed);
                    let wants_wake = st.shared.worker_wants_mouse_wake.load(Ordering::Relaxed);
                    if raw_triggered
                        && !screen_inactive
                        && (mouse_changed || was_suppressed || wants_wake)
                    {
                        Some((Arc::clone(&st.shared), ev))
                    } else {
                        None
                    }
                });
                if let Some((shared, ev)) = maybe_post {
                    shared.post_worker(WorkerCommand::RawMouse(ev));
                }
                LRESULT(0)
            }
            WM_INPUT_DEVICE_CHANGE => {
                let shared = DAEMON_STATE.with(|slot| {
                    let mut b = slot.try_borrow_mut().ok()?;
                    let st = b.as_mut()?;
                    st.raw_filter.clear_device_cache();
                    Some(Arc::clone(&st.shared))
                });
                if let Some(shared) = shared {
                    shared.post_worker(WorkerCommand::RawMouse(RawMouseEvent::DeviceChange));
                }
                LRESULT(0)
            }
            WM_WTSSESSION_CHANGE => {
                let code = wparam.0 as u32;
                if code == WTS_SESSION_LOCK || code == WTS_SESSION_UNLOCK {
                    let shared = DAEMON_STATE.with(|slot| {
                        slot.try_borrow()
                            .ok()
                            .and_then(|b| b.as_ref().map(|st| Arc::clone(&st.shared)))
                    });
                    if let Some(shared) = shared {
                        shared.post_worker(WorkerCommand::SessionLocked(code == WTS_SESSION_LOCK));
                    }
                }
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                let code = wparam.0 as u32;
                let shared = DAEMON_STATE.with(|slot| {
                    slot.try_borrow()
                        .ok()
                        .and_then(|b| b.as_ref().map(|st| Arc::clone(&st.shared)))
                });
                if let Some(shared) = shared {
                    if code == PBT_POWERSETTINGCHANGE && lparam.0 != 0 {
                        let pbs = lparam.0 as *const POWERBROADCAST_SETTING;
                        if (*pbs).PowerSetting == GUID_CONSOLE_DISPLAY_STATE
                            && (*pbs).DataLength >= 4
                        {
                            let state =
                                std::ptr::read_unaligned((*pbs).Data.as_ptr() as *const u32);
                            shared.post_worker(WorkerCommand::DisplayOff(state == 0));
                        }
                    } else if code == PBT_APMSUSPEND {
                        shared.post_worker(WorkerCommand::SystemSuspending);
                    } else if code == PBT_APMRESUMEAUTOMATIC || code == 7 {
                        shared.post_worker(WorkerCommand::SystemResumed);
                    }
                }
                LRESULT(1)
            }
            WM_DEVICECHANGE => {
                let code = wparam.0 as u32;
                if code == DBT_DEVICEARRIVAL || code == DBT_DEVICEREMOVECOMPLETE {
                    let shared = DAEMON_STATE.with(|slot| {
                        slot.try_borrow()
                            .ok()
                            .and_then(|b| b.as_ref().map(|st| Arc::clone(&st.shared)))
                    });
                    if let Some(shared) = shared {
                        shared.post_worker(WorkerCommand::DeviceChanged);
                    }
                }
                LRESULT(0)
            }
            WM_HOTKEY => {
                let shared = DAEMON_STATE.with(|slot| {
                    slot.try_borrow()
                        .ok()
                        .and_then(|b| b.as_ref().map(|st| Arc::clone(&st.shared)))
                });
                if let Some(shared) = shared {
                    if wparam.0 as i32 == HOTKEY_ID_PICK_WINDOW
                        && shared.picking_window.swap(false, Ordering::Relaxed)
                    {
                        unregister_pick_window_f3(hwnd);
                        if let Some(fg) = get_foreground_process_snapshot() {
                            shared.post_worker(WorkerCommand::PickWindowCaptured(fg));
                        } else {
                            with_tray_no_borrow(|tray| {
                                tray.update(
                                    None,
                                    "Pick Window failed: Could not identify the focused process",
                                );
                            });
                        }
                    }
                }
                LRESULT(0)
            }
            WM_TRAY_ICON => {
                let mouse_msg = (lparam.0 & 0xFFFF) as u32;
                if mouse_msg == WM_LBUTTONUP || mouse_msg == WM_RBUTTONUP {
                    let info = DAEMON_STATE.with(|slot| {
                        let b = slot.try_borrow().ok()?;
                        let st = b.as_ref()?;
                        let menu_state = st
                            .shared
                            .tray_menu_state
                            .lock()
                            .map(|m| m.clone())
                            .unwrap_or_default();
                        Some((Arc::clone(&st.shared), menu_state, st.tray.is_some()))
                    });
                    let Some((shared, menu_state, has_tray)) = info else {
                        return LRESULT(0);
                    };
                    if !has_tray {
                        return LRESULT(0);
                    }
                    // ZERO DAEMON_STATE borrows held while TrackPopupMenuEx runs its modal loop!
                    let selected_cmd = show_tray_context_menu(hwnd, &menu_state);
                    match selected_cmd {
                        Some(MENU_ID_SETTINGS) => open_settings_window(),
                        Some(MENU_ID_TOGGLE_ENABLED) => {
                            let next = !menu_state.detection_enabled;
                            if let Ok(mut m) = shared.tray_menu_state.lock() {
                                m.detection_enabled = next;
                            }
                            shared.post_worker(WorkerCommand::ToggleDetection(next));
                        }
                        Some(MENU_ID_PICK_WINDOW) => {
                            if register_pick_window_f3(hwnd) {
                                shared.picking_window.store(true, Ordering::Relaxed);
                                if let Ok(mut m) = shared.tray_menu_state.lock() {
                                    m.picking_window = true;
                                }
                                let default_rate = read_app_config(&shared.paths.config_ini)
                                    .settings
                                    .default_game_polling_rate;
                                let loading = load_loading_icon(PixelFormat::Bgra)
                                    .ok()
                                    .and_then(|b| create_hicon_from_bgra(&b).ok());
                                let msg = format!(
                                    "Focus the app or game, then press F3 to add it at {default_rate} Hz"
                                );
                                with_tray_no_borrow(|tray| tray.update(loading, &msg));
                            } else {
                                shared
                                    .error_logger
                                    .log("failed to register F3 for window picking", true);
                                with_tray_no_borrow(|tray| {
                                    tray.update(None, "Could not register F3 for window picking");
                                });
                            }
                        }
                        Some(MENU_ID_CHECK_UPDATES) => {
                            shared.post_worker(WorkerCommand::CheckUpdates { manual: true });
                        }
                        Some(MENU_ID_EXIT) => {
                            shared.post_worker(WorkerCommand::Shutdown);
                            with_tray_no_borrow(|tray| tray.remove());
                            unregister_pick_window_f3(hwnd);
                            PostQuitMessage(0);
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    let class_name: Vec<u16> = OsStr::new("RAPR_DaemonMessageWindow")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let title_w: Vec<u16> = OsStr::new("Razer auto polling rate")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let daemon_hwnd = unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(daemon_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);

        match CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        ) {
            Ok(h) => h,
            Err(err) => {
                error_logger.log(&format!("Failed to create daemon window: {err}"), true);
                return 1;
            }
        }
    };

    if let Ok(mut h) = shared.ui_hwnd.lock() {
        *h = daemon_hwnd.0 as isize;
    }

    let taskbar_created_msg = register_taskbar_created_msg();
    let initial_icon = load_loading_icon(PixelFormat::Bgra)
        .ok()
        .and_then(|b| create_hicon_from_bgra(&b).ok())
        .unwrap_or_default();
    let tray = ShellTrayIcon::new(
        daemon_hwnd,
        initial_icon,
        "Searching for supported polling-rate mouse",
    )
    .ok();

    let raw_ok = register_raw_mouse_input(daemon_hwnd).is_ok();

    // Register HID device arrival/removal, session lock/unlock, and display power notifications
    let dev_notify = unsafe {
        let mut filter = DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
            dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbcc_reserved: 0,
            dbcc_classguid: HidD_GetHidGuid(),
            dbcc_name: [0],
        };
        RegisterDeviceNotificationW(
            HANDLE(daemon_hwnd.0),
            &mut filter as *mut _ as *const _,
            REGISTER_NOTIFICATION_FLAGS(0),
        )
        .unwrap_or_default()
    };

    let wts_registered =
        unsafe { WTSRegisterSessionNotification(daemon_hwnd, NOTIFY_FOR_THIS_SESSION) }.is_ok();
    let power_notify = unsafe {
        RegisterPowerSettingNotification(
            HANDLE(daemon_hwnd.0),
            &GUID_CONSOLE_DISPLAY_STATE,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
        .ok()
    };

    DAEMON_STATE.with(|slot| {
        *slot.borrow_mut() = Some(DaemonUiState {
            shared: Arc::clone(&shared),
            tray,
            icon_cache: TrayIconBitmapCache::new(),
            raw_filter: RawMouseFilter::new(),
            taskbar_created_msg,
            settings_hwnd: None,
            prompt_hwnd: None,
            progress_hwnd: None,
            changelog_hwnd: None,
            dev_notify,
            power_notify,
            wts_registered,
        });
    });

    // Install native event-driven foreground hook on this Win32 UI thread!
    let shared_fg = Arc::clone(&shared);
    let _fg_hook = ForegroundEventHook::install(move |event, hwnd| {
        let is_foreground_event =
            event == windows::Win32::UI::WindowsAndMessaging::EVENT_SYSTEM_FOREGROUND;
        let event_hwnd = (hwnd != 0).then_some(hwnd);
        shared_fg.post_worker(WorkerCommand::ForegroundChanged {
            event_hwnd,
            is_foreground_event,
        });
    });

    // Spawn backend worker thread
    let worker_shared = Arc::clone(&shared);
    let initial_settings = initial_cfg.settings;
    let worker_handle = std::thread::Builder::new()
        .name("rapr-backend".to_string())
        .spawn(move || {
            let engine = BackendEngine::new(worker_shared, initial_settings);
            engine.run_loop();
        })
        .expect("spawn backend worker");

    if raw_ok {
        shared.post_worker(WorkerCommand::RawMouse(RawMouseEvent::Ready));
    }

    // Native Win32 message loop (0% CPU while idle!)
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Clean teardown
    shared.post_worker(WorkerCommand::Shutdown);
    let _ = worker_handle.join();

    DAEMON_STATE.with(|slot| {
        if let Some(mut st) = slot.borrow_mut().take() {
            if let Some(mut tray) = st.tray.take() {
                tray.remove();
            }
            if !st.dev_notify.0.is_null() {
                unsafe {
                    let _ = UnregisterDeviceNotification(st.dev_notify);
                }
            }
            if let Some(pn) = st.power_notify.take() {
                unsafe {
                    let _ = UnregisterPowerSettingNotification(pn);
                }
            }
            if st.wts_registered {
                unsafe {
                    let _ = WTSUnRegisterSessionNotification(daemon_hwnd);
                }
            }
        }
    });
    unsafe {
        let _ = DestroyWindow(daemon_hwnd);
    }
    0
}

#[cfg(not(windows))]
pub fn run_native_app() -> i32 {
    eprintln!("RazerAutoPollingRate is a native Windows application.");
    1
}
