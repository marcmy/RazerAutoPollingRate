use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::hardware::pulsar_protocol::BatteryReply;

/// 21-point Bibimbap/Pulsar voltage calibration curve (0%..100% in 5% steps).
pub const VOLTAGE_MV: [u16; 21] = [
    3050, 3420, 3480, 3540, 3600, 3660, 3720, 3760, 3800, 3840, 3880, 3920, 3940, 3960, 3980, 4000,
    4020, 4040, 4060, 4080, 4110,
];

pub const HISTORY_MAX_AGE_MS: i64 = 30 * 60 * 1000;
pub const MAX_HISTORY_ENTRIES: usize = 16;
pub const RISE_PER_MS: f64 = 0.028 / 1000.0;
pub const FALL_PER_MS: f64 = 0.014 / 1000.0;
pub const FULL_REPORTS_REQUIRED: u32 = 8;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatteryHistoryEntry {
    pub level: Option<f64>,
    pub timestamp: i64,
    pub charging: bool,
    #[serde(rename = "fullReports", default)]
    pub full_reports: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedBatteryEntry {
    pub level: f64,
    pub timestamp: i64,
    pub charging: bool,
    #[serde(rename = "fullReports", default)]
    pub full_reports: u32,
}

pub fn is_valid_battery_id(id: &str) -> bool {
    id.len() == 6
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn battery_percent_from_voltage(voltage_mv: Option<u16>) -> Option<u8> {
    let mv = voltage_mv?;
    if !(2500..=4500).contains(&mv) {
        return None;
    }
    if mv <= VOLTAGE_MV[0] {
        return Some(0);
    }
    if mv >= VOLTAGE_MV[VOLTAGE_MV.len() - 1] {
        return Some(100);
    }
    for upper in 1..VOLTAGE_MV.len() {
        if VOLTAGE_MV[upper] >= mv {
            let lower = VOLTAGE_MV[upper - 1];
            let span = (VOLTAGE_MV[upper] - lower) as f64;
            let pct = ((upper - 1) * 5) as f64 + 5.0 * ((mv - lower) as f64) / span;
            return Some(js_round(pct).clamp(0.0, 100.0) as u8);
        }
    }
    Some(100)
}

fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}

type SaveBatteryHistoryFn = Box<dyn FnMut(&HashMap<String, PersistedBatteryEntry>) + Send>;

pub struct PulsarBatteryEstimator {
    /// Ordered LRU entries: `(key, entry)` oldest first, newest last.
    history: Vec<(String, BatteryHistoryEntry)>,
    save_fn: SaveBatteryHistoryFn,
}

impl PulsarBatteryEstimator {
    pub fn new(
        initial_persisted: Option<HashMap<String, serde_json::Value>>,
        save_fn: impl FnMut(&HashMap<String, PersistedBatteryEntry>) + Send + 'static,
    ) -> Self {
        let mut parsed: Vec<(String, BatteryHistoryEntry)> = Vec::new();
        if let Some(raw_map) = initial_persisted {
            for (k, val) in raw_map {
                if !is_valid_battery_id(&k) {
                    continue;
                }
                let Some(obj) = val.as_object() else {
                    continue;
                };
                let Some(level) = obj.get("level").and_then(|v| v.as_f64()) else {
                    continue;
                };
                if !level.is_finite() || !(0.0..=100.0).contains(&level) {
                    continue;
                }
                let Some(timestamp) = obj.get("timestamp").and_then(|v| v.as_i64()) else {
                    continue;
                };
                let Some(charging) = obj.get("charging").and_then(|v| v.as_bool()) else {
                    continue;
                };
                let full_reports =
                    obj.get("fullReports").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                parsed.push((
                    k,
                    BatteryHistoryEntry {
                        level: Some(level),
                        timestamp,
                        charging,
                        full_reports,
                    },
                ));
            }
            parsed.sort_by_key(|(_, e)| e.timestamp);
            if parsed.len() > MAX_HISTORY_ENTRIES {
                let drop_n = parsed.len() - MAX_HISTORY_ENTRIES;
                parsed.drain(0..drop_n);
            }
        }
        Self {
            history: parsed,
            save_fn: Box::new(save_fn),
        }
    }

    pub fn estimate(
        &mut self,
        status: &BatteryReply,
        fallback_key: &str,
        timestamp_ms: i64,
    ) -> Option<u8> {
        let stable_id = status
            .battery_id
            .as_deref()
            .filter(|id| is_valid_battery_id(id));
        let key = stable_id.unwrap_or(fallback_key).to_string();

        let previous = self
            .history
            .iter()
            .find(|(k, _)| k == &key)
            .map(|(_, e)| e.clone());

        let elapsed = previous
            .as_ref()
            .map(|p| timestamp_ms - p.timestamp)
            .unwrap_or(i64::MAX);
        let recent = previous.is_some() && (0..=HISTORY_MAX_AGE_MS).contains(&elapsed);

        let raw = status.battery_percent;
        let voltage_level = battery_percent_from_voltage(status.voltage_mv);
        let target = if raw == 0 {
            0
        } else {
            voltage_level.unwrap_or(raw)
        };

        let full_reports = if status.charging && raw == 100 {
            let prior = if recent {
                previous.as_ref().map(|p| p.full_reports).unwrap_or(0)
            } else {
                0
            };
            prior.saturating_add(1)
        } else {
            0
        };

        let level: Option<f64> = if raw == 0 {
            Some(0.0)
        } else if full_reports >= FULL_REPORTS_REQUIRED {
            Some(100.0)
        } else if !recent || previous.as_ref().and_then(|p| p.level).is_none() {
            if status.charging {
                None
            } else {
                Some(f64::from(target))
            }
        } else {
            let prev = previous.as_ref().expect("checked recent");
            let prev_level = prev.level.expect("checked some");
            if status.charging != prev.charging {
                Some(prev_level)
            } else if status.charging {
                if (prev_level - 100.0).abs() < f64::EPSILON {
                    Some(100.0)
                } else {
                    let max_rise = prev_level + (elapsed as f64) * RISE_PER_MS;
                    let candidate = prev_level.max(f64::from(target).min(max_rise)).min(99.0);
                    Some(candidate)
                }
            } else {
                let min_fall = prev_level - (elapsed as f64) * FALL_PER_MS;
                let max_rise = prev_level + (elapsed as f64) * RISE_PER_MS;
                let candidate = min_fall.max(f64::from(target).min(max_rise));
                Some(candidate.clamp(0.0, 100.0))
            }
        };

        // Update LRU: remove old entry if present and push newest at back
        self.history.retain(|(k, _)| k != &key);
        self.history.push((
            key,
            BatteryHistoryEntry {
                level,
                timestamp: timestamp_ms,
                charging: status.charging,
                full_reports,
            },
        ));
        while self.history.len() > MAX_HISTORY_ENTRIES {
            self.history.remove(0);
        }

        if stable_id.is_some() && level.is_some() {
            let persisted: HashMap<String, PersistedBatteryEntry> = self
                .history
                .iter()
                .filter_map(|(k, e)| {
                    if !is_valid_battery_id(k) {
                        return None;
                    }
                    let lvl = e.level?;
                    Some((
                        k.clone(),
                        PersistedBatteryEntry {
                            level: lvl,
                            timestamp: e.timestamp,
                            charging: e.charging,
                            full_reports: e.full_reports,
                        },
                    ))
                })
                .collect();
            (self.save_fn)(&persisted);
        }

        level.map(|v| js_round(v).clamp(0.0, 100.0) as u8)
    }
}
