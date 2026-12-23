use std::sync::{Arc, Mutex};

use thiserror::Error;

use crate::hardware::activity::MouseActivityTracker;
use crate::hardware::devices::{ConnectionKind, MouseBackendKind, MouseIdentity};
use crate::hardware::discovery::DiscoverySummary;
use crate::hardware::pulsar_protocol::BatteryReply;
use crate::hardware::win_usb_enum::UsbDeviceSummary;

#[derive(Debug, Error)]
pub enum BackendError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Transport(String),
    #[error("{0}")]
    Protocol(String),
    #[error("{0}")]
    WriteDenied(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackendCapabilities {
    pub turbo_mode: bool,
    pub battery: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceRuntimeInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: Option<String>,
    pub product_name: Option<String>,
    pub path: Option<String>,
}

pub trait MouseBackend: Send {
    fn id(&self) -> &'static str;
    fn name(&self) -> Option<&str>;
    fn connection(&self) -> Option<ConnectionKind>;
    fn can_write(&self) -> bool;
    fn supported_rates(&self) -> &[u32];
    fn is_8k_compatible(&self) -> bool;
    fn capabilities(&self) -> BackendCapabilities;
    fn device_info(&self) -> &DeviceRuntimeInfo;

    fn discover(&mut self) -> Result<(), BackendError>;
    fn open(&mut self) -> Result<(), BackendError>;
    fn close(&mut self);

    fn get_polling_rate(&mut self) -> Result<u32, BackendError>;
    fn set_polling_rate(&mut self, rate: u32) -> Result<u32, BackendError>;

    fn get_active_profile(&mut self) -> Result<u8, BackendError> {
        Err(BackendError::Unsupported(
            "Active profile query is not supported by this backend".to_string(),
        ))
    }

    fn get_turbo_mode(&mut self) -> Result<bool, BackendError> {
        Err(BackendError::Unsupported(
            "Turbo Mode is not supported by this backend".to_string(),
        ))
    }

    fn set_turbo_mode(
        &mut self,
        _enabled: bool,
        _expected_profile: u8,
    ) -> Result<bool, BackendError> {
        Err(BackendError::Unsupported(
            "Turbo Mode is not supported by this backend".to_string(),
        ))
    }

    fn get_battery_status(&mut self) -> Result<BatteryReply, BackendError> {
        Err(BackendError::Unsupported(
            "Battery telemetry is not supported by this backend".to_string(),
        ))
    }
}

/// Immediately retries `callback` up to `attempts` times with zero delay between attempts.
pub fn retry_immediately<T, E, F, OnFail>(
    attempts: usize,
    mut callback: F,
    mut on_failure: OnFail,
) -> Result<T, E>
where
    F: FnMut(usize) -> Result<T, E>,
    OnFail: FnMut(&E, usize, usize),
{
    assert!(attempts >= 1, "retry_immediately requires attempts >= 1");
    let mut last_err = None;
    for attempt in 1..=attempts {
        match callback(attempt) {
            Ok(val) => return Ok(val),
            Err(err) => {
                on_failure(&err, attempt, attempts);
                last_err = Some(err);
            }
        }
    }
    Err(last_err.expect("at least one attempt ran"))
}

/// Overlap guard preventing concurrent polling checks while coalescing N rerun requests
/// received during an active check into exactly 1 follow-up run.
#[derive(Debug, Default)]
pub struct CheckGuard {
    state: Mutex<CheckGuardState>,
}

#[derive(Debug, Default)]
struct CheckGuardState {
    running: bool,
    rerun_pending: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum GuardRunResult<T> {
    Skipped,
    Ran { value: T, should_rerun: bool },
}

impl CheckGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_running(&self) -> bool {
        self.state.lock().map(|s| s.running).unwrap_or(false)
    }

    pub fn request_rerun(&self) -> bool {
        if let Ok(mut s) = self.state.lock() {
            if s.running {
                s.rerun_pending = true;
                return false;
            }
            return true;
        }
        false
    }

    pub fn try_run<T>(&self, work: impl FnOnce() -> T) -> GuardRunResult<T> {
        {
            let Ok(mut s) = self.state.lock() else {
                return GuardRunResult::Skipped;
            };
            if s.running {
                return GuardRunResult::Skipped;
            }
            s.running = true;
            s.rerun_pending = false;
        }

        let value = work();

        let should_rerun = if let Ok(mut s) = self.state.lock() {
            s.running = false;
            let pending = s.rerun_pending;
            s.rerun_pending = false;
            pending
        } else {
            false
        };

        GuardRunResult::Ran {
            value,
            should_rerun,
        }
    }
}

/// Wraps a backend so that any failed hardware operation latches presentation suppression
/// (hiding product name and Turbo capability until real Raw Input arrives for that mouse),
/// while still allowing subsequent probes to run.
pub struct PresentationAwareBackend {
    inner: Box<dyn MouseBackend>,
    identity: MouseIdentity,
    tracker: Arc<Mutex<MouseActivityTracker>>,
    suppressed_info: DeviceRuntimeInfo,
}

impl PresentationAwareBackend {
    pub fn new(
        inner: Box<dyn MouseBackend>,
        identity: MouseIdentity,
        tracker: Arc<Mutex<MouseActivityTracker>>,
    ) -> Self {
        let mut suppressed_info = inner.device_info().clone();
        suppressed_info.product_name = None;
        Self {
            inner,
            identity,
            tracker,
            suppressed_info,
        }
    }

    fn is_suppressed(&self) -> bool {
        self.tracker
            .lock()
            .map(|t| t.is_presentation_suppressed(&self.identity))
            .unwrap_or(false)
    }

    fn latch_suppression(&self) {
        if let Ok(mut t) = self.tracker.lock() {
            t.suppress_presentation(&self.identity);
        }
    }

    fn sync_suppressed_info(&mut self) {
        let mut info = self.inner.device_info().clone();
        info.product_name = None;
        self.suppressed_info = info;
    }
}

impl MouseBackend for PresentationAwareBackend {
    fn id(&self) -> &'static str {
        self.inner.id()
    }

    fn name(&self) -> Option<&str> {
        if self.is_suppressed() {
            None
        } else {
            self.inner.name()
        }
    }

    fn connection(&self) -> Option<ConnectionKind> {
        self.inner.connection()
    }

    fn can_write(&self) -> bool {
        self.inner.can_write()
    }

    fn supported_rates(&self) -> &[u32] {
        self.inner.supported_rates()
    }

    fn is_8k_compatible(&self) -> bool {
        self.inner.is_8k_compatible()
    }

    fn capabilities(&self) -> BackendCapabilities {
        let mut caps = self.inner.capabilities();
        if self.is_suppressed() {
            caps.turbo_mode = false;
        }
        caps
    }

    fn device_info(&self) -> &DeviceRuntimeInfo {
        if self.is_suppressed() {
            &self.suppressed_info
        } else {
            self.inner.device_info()
        }
    }

    fn discover(&mut self) -> Result<(), BackendError> {
        let res = self.inner.discover();
        self.sync_suppressed_info();
        if res.is_err() {
            self.latch_suppression();
        }
        res
    }

    fn open(&mut self) -> Result<(), BackendError> {
        let res = self.inner.open();
        if res.is_err() {
            self.latch_suppression();
        }
        res
    }

    fn close(&mut self) {
        self.inner.close();
    }

    fn get_polling_rate(&mut self) -> Result<u32, BackendError> {
        let res = self.inner.get_polling_rate();
        if res.is_err() {
            self.latch_suppression();
        }
        res
    }

    fn set_polling_rate(&mut self, rate: u32) -> Result<u32, BackendError> {
        let res = self.inner.set_polling_rate(rate);
        if res.is_err() {
            self.latch_suppression();
        }
        res
    }

    fn get_active_profile(&mut self) -> Result<u8, BackendError> {
        let res = self.inner.get_active_profile();
        if res.is_err() {
            self.latch_suppression();
        }
        res
    }

    fn get_turbo_mode(&mut self) -> Result<bool, BackendError> {
        let res = self.inner.get_turbo_mode();
        if res.is_err() {
            self.latch_suppression();
        }
        res
    }

    fn set_turbo_mode(
        &mut self,
        enabled: bool,
        expected_profile: u8,
    ) -> Result<bool, BackendError> {
        let res = self.inner.set_turbo_mode(enabled, expected_profile);
        if res.is_err() {
            self.latch_suppression();
        }
        res
    }

    fn get_battery_status(&mut self) -> Result<BatteryReply, BackendError> {
        self.inner.get_battery_status()
    }
}

pub struct PreferredBackendSelection {
    pub backend: Box<dyn MouseBackend>,
    pub selected_mouse: MouseIdentity,
    pub connection_token: Option<String>,
    pub discovery: DiscoverySummary,
}

/// Selects and constructs the preferred mouse backend from fresh USB enumeration + activity state.
/// Never constructs a backend for unknown Pulsar PIDs (emits `pulsar_usb_detected` with `supported: false`).
pub fn select_preferred_mouse_backend<FRazer, FPulsar, FLogitech, FDiag>(
    devices: &[UsbDeviceSummary],
    tracker: Arc<Mutex<MouseActivityTracker>>,
    mut create_razer: FRazer,
    mut create_pulsar: FPulsar,
    mut create_logitech: FLogitech,
    mut on_diagnostic: FDiag,
) -> Result<PreferredBackendSelection, BackendError>
where
    FRazer: FnMut(Option<u16>, Option<String>) -> Result<Box<dyn MouseBackend>, BackendError>,
    FPulsar: FnMut(u16, Option<String>, bool) -> Result<Box<dyn MouseBackend>, BackendError>,
    FLogitech: FnMut(u16) -> Result<Box<dyn MouseBackend>, BackendError>,
    FDiag: FnMut(&str, serde_json::Map<String, serde_json::Value>),
{
    let discovery = DiscoverySummary::classify(devices);

    for unknown in &discovery.unknown_pulsar {
        let mut map = serde_json::Map::new();
        map.insert(
            "vendorId".to_string(),
            serde_json::Value::from(unknown.vendor_id),
        );
        map.insert(
            "productId".to_string(),
            serde_json::Value::from(unknown.product_id),
        );
        map.insert("supported".to_string(), serde_json::Value::Bool(false));
        on_diagnostic("pulsar_usb_detected", map);
    }

    let selected = tracker
        .lock()
        .ok()
        .and_then(|mut t| t.choose_preferred_mouse(&discovery))
        .ok_or_else(|| {
            BackendError::NotFound(
                "No supported Razer, Pulsar or Logitech polling-rate mouse found".to_string(),
            )
        })?;

    let connection_token = discovery.connection_token(&selected);

    let inner = match selected.backend {
        MouseBackendKind::Razer => {
            create_razer(Some(selected.product_id), selected.serial_number.clone())?
        }
        MouseBackendKind::Pulsar => {
            let allow_writes =
                selected.product_id == crate::hardware::devices::CRAZYLIGHT_WIRELESS_PID;
            create_pulsar(
                selected.product_id,
                selected.serial_number.clone(),
                allow_writes,
            )?
        }
        MouseBackendKind::Logitech => create_logitech(selected.product_id)?,
    };

    let backend: Box<dyn MouseBackend> = Box::new(PresentationAwareBackend::new(
        inner,
        selected.clone(),
        tracker,
    ));

    Ok(PreferredBackendSelection {
        backend,
        selected_mouse: selected,
        connection_token,
        discovery,
    })
}
