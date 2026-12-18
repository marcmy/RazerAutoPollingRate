use std::collections::HashMap;

use crate::hardware::devices::ConnectionKind;
use crate::hardware::pulsar_battery::{PersistedBatteryEntry, PulsarBatteryEstimator};
use crate::hardware::runtime::MouseBackend;

pub const BATTERY_REFRESH_MS: i64 = 60_000;
/// Relaxed background battery refresh cadence (5 minutes) while operating wirelessly
/// with Settings closed, reducing wireless RF queries by 5x while preserving calibration.
pub const WIRELESS_BACKGROUND_BATTERY_REFRESH_MS: i64 = 5 * 60_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MouseTelemetry {
    pub battery_percent: Option<u8>,
    pub charging: Option<bool>,
    pub battery_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TelemetryFormatInput<'a> {
    pub connection: Option<ConnectionKind>,
    pub battery_percent: Option<u8>,
    pub charging: Option<bool>,
    pub queries_paused: bool,
    pub _marker: std::marker::PhantomData<&'a ()>,
}

/// Formats hardware telemetry details for the tray tooltip and Settings status line.
pub fn format_mouse_telemetry(
    connection: Option<ConnectionKind>,
    battery_percent: Option<u8>,
    charging: Option<bool>,
    queries_paused: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    match connection {
        Some(ConnectionKind::Wired) => parts.push("Wired".to_string()),
        Some(ConnectionKind::Wireless) => parts.push("Wireless".to_string()),
        None => {}
    }

    if let Some(pct) = battery_percent {
        if queries_paused {
            parts.push(format!("{pct}% battery (cached while idle)"));
        } else {
            parts.push(format!("{pct}% battery"));
        }
    }

    if charging == Some(true) {
        parts.push("Charging".to_string());
        if battery_percent.is_none() {
            parts.push("Battery percentage unavailable".to_string());
        }
    } else if charging == Some(false) && connection == Some(ConnectionKind::Wired) {
        parts.push("Not charging".to_string());
    }

    parts.join(" · ")
}

pub struct MouseTelemetryReader {
    estimator: PulsarBatteryEstimator,
    cache_key: Option<String>,
    checked_at_ms: Option<i64>,
    cached: MouseTelemetry,
    refresh_ms: i64,
}

impl MouseTelemetryReader {
    pub fn new(
        initial_history: Option<HashMap<String, serde_json::Value>>,
        save_history: impl FnMut(&HashMap<String, PersistedBatteryEntry>) + Send + 'static,
    ) -> Self {
        Self {
            estimator: PulsarBatteryEstimator::new(initial_history, save_history),
            cache_key: None,
            checked_at_ms: None,
            cached: MouseTelemetry::default(),
            refresh_ms: BATTERY_REFRESH_MS,
        }
    }

    pub fn reset(&mut self) {
        self.cache_key = None;
        self.checked_at_ms = None;
        self.cached = MouseTelemetry::default();
    }

    pub fn is_due(&self, now_ms: i64) -> bool {
        self.is_due_with_interval(now_ms, self.refresh_ms)
    }

    pub fn is_due_with_interval(&self, now_ms: i64, refresh_ms: i64) -> bool {
        match self.checked_at_ms {
            None => true,
            Some(prev) => now_ms - prev >= refresh_ms,
        }
    }

    pub fn remaining_until_due_ms(&self, now_ms: i64) -> u64 {
        self.remaining_until_due_ms_with_interval(now_ms, self.refresh_ms)
    }

    pub fn remaining_until_due_ms_with_interval(&self, now_ms: i64, refresh_ms: i64) -> u64 {
        match self.checked_at_ms {
            None => 0,
            Some(prev) => (refresh_ms - (now_ms - prev)).max(0) as u64,
        }
    }

    pub fn read(&mut self, backend: &mut dyn MouseBackend, now_ms: i64) -> MouseTelemetry {
        self.read_with_interval(backend, now_ms, self.refresh_ms)
    }

    pub fn read_with_interval(
        &mut self,
        backend: &mut dyn MouseBackend,
        now_ms: i64,
        refresh_ms: i64,
    ) -> MouseTelemetry {
        if !backend.capabilities().battery {
            self.reset();
            return MouseTelemetry::default();
        }

        let info = backend.device_info();
        let key = format!(
            "{}:{:04x}:{:04x}:{}:{}",
            backend.id(),
            info.vendor_id,
            info.product_id,
            info.path.as_deref().unwrap_or(""),
            info.serial_number.as_deref().unwrap_or("")
        );

        let key_changed = self.cache_key.as_deref() != Some(key.as_str());
        if !key_changed && !self.is_due_with_interval(now_ms, refresh_ms) {
            return self.cached.clone();
        }

        // Stamp checked_at_ms BEFORE calling the device so errors back off for `refresh_ms`.
        self.cache_key = Some(key.clone());
        self.checked_at_ms = Some(now_ms);

        match backend.get_battery_status() {
            Ok(status) => {
                let estimated_percent = if backend.id() == "pulsar-x2-crazylight" {
                    self.estimator.estimate(&status, &key, now_ms)
                } else {
                    Some(status.battery_percent)
                };
                self.cached = MouseTelemetry {
                    battery_percent: estimated_percent,
                    charging: Some(status.charging),
                    battery_error: None,
                };
            }
            Err(err) => {
                self.cached = MouseTelemetry {
                    battery_percent: None,
                    charging: None,
                    battery_error: Some(err.to_string()),
                };
            }
        }

        self.cached.clone()
    }
}
