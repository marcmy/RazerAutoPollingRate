pub const NO_SUPPORTED_MOUSE_CONNECTED: &str = "No supported mouse connected";
pub const NO_SUPPORTED_MOUSE_FOUND: &str =
    "No supported mouse found - Is it disconnected, sleeping, or powered off?";
const MOUSE_PREFIX: &str = "Mouse: ";
const TURBO_MARKER: &str = " · Turbo ";

/// Eliminates transient CrazyLight Turbo flicker during probes and normalizes all disconnected
/// status variants into one coherent message (exact parity with `mouseStatusPresentation.js`).
#[derive(Debug, Default)]
pub struct MouseStatusNormalizer {
    last_stable_turbo_text: Option<String>,
}

impl MouseStatusNormalizer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn normalize(&mut self, value: &str) -> String {
        if value.starts_with(NO_SUPPORTED_MOUSE_CONNECTED) || value == NO_SUPPORTED_MOUSE_FOUND {
            self.last_stable_turbo_text = None;
            return NO_SUPPORTED_MOUSE_FOUND.to_string();
        }

        if !value.starts_with(MOUSE_PREFIX) {
            return value.to_string();
        }

        if let Some(turbo_idx) = value.find(TURBO_MARKER) {
            let turbo_state = value[turbo_idx + TURBO_MARKER.len()..].to_ascii_lowercase();
            if turbo_state == "on" || turbo_state == "off" {
                self.last_stable_turbo_text = Some(value.to_string());
            }
            return value.to_string();
        }

        if let Some(stable) = &self.last_stable_turbo_text {
            let expected_prefix = format!("{value}{TURBO_MARKER}");
            if stable.starts_with(&expected_prefix) {
                return stable.clone();
            }
        }

        self.last_stable_turbo_text = None;
        value.to_string()
    }
}
