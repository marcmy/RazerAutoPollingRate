use std::collections::{HashMap, HashSet};

use crate::hardware::devices::{
    is_wired_crazylight, is_wireless_crazylight, MouseBackendKind, MouseIdentity,
};
use crate::hardware::discovery::DiscoverySummary;
use crate::hardware::raw_input::RawMouseEvent;

#[derive(Debug, Default)]
pub struct MouseActivityTracker {
    selected_mouse: Option<MouseIdentity>,
    last_activity: HashMap<String, u64>,
    presentation_suppressed: HashSet<String>,
    raw_input_ready: bool,
    connection_generation: u64,
}

impl MouseActivityTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_monitoring_ready(&self) -> bool {
        self.raw_input_ready
    }

    pub fn set_monitoring_ready(&mut self, ready: bool) {
        self.raw_input_ready = ready;
        if ready {
            self.connection_generation = self.connection_generation.saturating_add(1);
        }
    }

    pub fn get_connection_generation(&self) -> u64 {
        self.connection_generation
    }

    pub fn selected_mouse(&self) -> Option<&MouseIdentity> {
        self.selected_mouse.as_ref()
    }

    pub fn get_last_activity(&self, mouse: Option<&MouseIdentity>) -> u64 {
        let Some(m) = mouse else {
            return 0;
        };
        if let Some(&ts) = self.last_activity.get(&m.key()) {
            return ts;
        }
        // Fallback match ignoring serial if serial wasn't available from Raw Input
        let prefix = format!(
            "{}:{:04x}:{:04x}:",
            m.backend.as_str(),
            m.vendor_id,
            m.product_id
        );
        self.last_activity
            .iter()
            .filter(|(k, _)| k.starts_with(&prefix))
            .map(|(_, &v)| v)
            .max()
            .unwrap_or(0)
    }

    pub fn suppress_presentation(&mut self, mouse: &MouseIdentity) {
        self.presentation_suppressed.insert(mouse.key());
    }

    pub fn is_presentation_suppressed(&self, mouse: &MouseIdentity) -> bool {
        if self.presentation_suppressed.contains(&mouse.key()) {
            return true;
        }
        let prefix = format!(
            "{}:{:04x}:{:04x}:",
            mouse.backend.as_str(),
            mouse.vendor_id,
            mouse.product_id
        );
        self.presentation_suppressed
            .iter()
            .any(|k| k.starts_with(&prefix))
    }

    fn clear_suppression_for(&mut self, mouse: &MouseIdentity) {
        let prefix = format!(
            "{}:{:04x}:{:04x}:",
            mouse.backend.as_str(),
            mouse.vendor_id,
            mouse.product_id
        );
        self.presentation_suppressed
            .retain(|k| !k.starts_with(&prefix));
    }

    /// Record real mouse activity (wakes idle mouse, clears presentation suppression,
    /// selects active mouse). Returns `true` if the active mouse changed or woke up
    /// (caller should trigger an immediate check).
    pub fn record_activity(&mut self, mouse: MouseIdentity, now_ms: u64) -> bool {
        self.last_activity.insert(mouse.key(), now_ms);
        self.clear_suppression_for(&mouse);
        self.selected_mouse = Some(mouse);
        true
    }

    /// Record a continuous-motion heartbeat (`INPUT`). Updates `last_activity` ONLY if `mouse`
    /// matches the currently selected mouse; never switches vendors and never triggers a check.
    pub fn record_heartbeat(&mut self, mouse: &MouseIdentity, now_ms: u64) {
        if let Some(selected) = &self.selected_mouse {
            if selected.same_known_mouse(mouse) {
                self.last_activity.insert(selected.key(), now_ms);
                self.last_activity.insert(mouse.key(), now_ms);
            }
        }
    }

    /// Processes a `RawMouseEvent` and returns `true` when an immediate polling check should run.
    pub fn handle_raw_event(&mut self, event: &RawMouseEvent, now_ms: u64) -> bool {
        match event {
            RawMouseEvent::Ready => {
                self.set_monitoring_ready(true);
                false
            }
            RawMouseEvent::DeviceChange => {
                self.connection_generation = self.connection_generation.saturating_add(1);
                self.selected_mouse
                    .as_ref()
                    .map(|m| m.backend == MouseBackendKind::Pulsar)
                    .unwrap_or(false)
            }
            RawMouseEvent::Mouse { identity, .. } => {
                if let Some(id) = identity {
                    self.record_activity(id.clone(), now_ms)
                } else {
                    false
                }
            }
            RawMouseEvent::InputHeartbeat { identity, .. } => {
                if let Some(id) = identity {
                    self.record_heartbeat(id, now_ms);
                }
                false
            }
        }
    }

    /// Chooses the preferred mouse given the latest passive USB discovery snapshot.
    /// Sticky vendor invariant: once `selected_mouse` is set, passive USB enumeration NEVER
    /// switches vendors (protects sleeping wireless mice); within Pulsar, automatically follows
    /// cable attach (wired) and cable unplug (wireless).
    pub fn choose_preferred_mouse(
        &mut self,
        discovery: &DiscoverySummary,
    ) -> Option<MouseIdentity> {
        let available = discovery.available_mice();

        if let Some(selected) = self.selected_mouse.clone() {
            if selected.backend == MouseBackendKind::Pulsar {
                if let Some(wired) = available
                    .iter()
                    .find(|m| is_wired_crazylight(m.vendor_id, m.product_id))
                {
                    self.selected_mouse = Some(wired.clone());
                    return Some(wired.clone());
                }
                if is_wired_crazylight(selected.vendor_id, selected.product_id) {
                    if let Some(wireless) = available
                        .iter()
                        .find(|m| is_wireless_crazylight(m.vendor_id, m.product_id))
                    {
                        self.selected_mouse = Some(wireless.clone());
                        return Some(wireless.clone());
                    }
                }
            }
            // Keep sticky selection even if currently sleeping/absent from USB enumeration.
            return Some(selected);
        }

        // No sticky selection yet: pick available mouse with newest activity timestamp, else fallback.
        let mut best_by_activity: Option<(u64, MouseIdentity)> = None;
        for m in &available {
            let ts = self.get_last_activity(Some(m));
            if ts > 0
                && best_by_activity
                    .as_ref()
                    .map(|(best_ts, _)| ts > *best_ts)
                    .unwrap_or(true)
            {
                best_by_activity = Some((ts, m.clone()));
            }
        }

        let chosen = best_by_activity
            .map(|(_, m)| m)
            .or_else(|| discovery.fallback_mouse())
            .or_else(|| available.into_iter().next());

        if let Some(m) = chosen {
            self.selected_mouse = Some(m.clone());
            Some(m)
        } else {
            None
        }
    }
}
