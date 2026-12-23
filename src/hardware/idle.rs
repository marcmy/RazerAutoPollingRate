use crate::hardware::devices::{is_wireless_crazylight, MouseBackendKind, MouseIdentity};

pub const MOUSE_IDLE_MS: u64 = 10_000;
/// Idle pauses shorter than 10 minutes resume without sending RF verification reads,
/// provided the target rate, Turbo state, selection, and USB connection are unchanged.
pub const SHORT_IDLE_REVERIFY_MS: u64 = 10 * 60_000;

#[derive(Debug, Clone)]
pub struct IdleCheckInput<'a> {
    pub mouse: Option<&'a MouseIdentity>,
    pub connection_token: Option<&'a str>,
    pub last_input_ms: u64,
    pub monitor_ready: bool,
    pub target_rate: u32,
    pub turbo_target: bool,
    pub enabled: bool,
    pub selection_key: &'a str,
    pub now_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleDecision {
    pub pause: bool,
    pub entered_idle: bool,
    pub resumed: bool,
    pub skip_verification: bool,
    pub idle_age_ms: u64,
    pub signature: String,
    pub eligible: bool,
}

/// Sleep-preservation policy for the validated wireless Pulsar X2 CrazyLight (`3710:5406`) and,
/// for its idle pause only, the Logitech receiver.
/// Stops all HID/USB configuration and battery queries after 10 seconds without real mouse input
/// once rate & Turbo state are verified, avoids redundant rate/Turbo reads while active, and
/// skips RF re-verification after short idle pauses (< 10 minutes) when nothing changed.
#[derive(Debug)]
pub struct MouseIdlePolicy {
    idle_ms: u64,
    reverify_after_idle_ms: u64,
    started_at_ms: u64,
    verified_signature: Option<String>,
    paused: bool,
    paused_at_ms: Option<u64>,
}

impl MouseIdlePolicy {
    pub fn new(started_at_ms: u64) -> Self {
        Self::with_idle_ms(started_at_ms, MOUSE_IDLE_MS)
    }

    pub fn with_idle_ms(started_at_ms: u64, idle_ms: u64) -> Self {
        Self::with_idle_and_reverify_ms(started_at_ms, idle_ms, SHORT_IDLE_REVERIFY_MS)
    }

    pub fn with_idle_and_reverify_ms(
        started_at_ms: u64,
        idle_ms: u64,
        reverify_after_idle_ms: u64,
    ) -> Self {
        Self {
            idle_ms,
            reverify_after_idle_ms,
            started_at_ms,
            verified_signature: None,
            paused: false,
            paused_at_ms: None,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn mark_verified(&mut self, signature: String) {
        self.verified_signature = Some(signature);
    }

    pub fn reset(&mut self) {
        self.verified_signature = None;
        self.paused = false;
        self.paused_at_ms = None;
    }

    pub fn remaining_until_idle_ms(&self, last_input_ms: u64, now_ms: u64) -> u64 {
        let reference = last_input_ms.max(self.started_at_ms);
        let age = now_ms.saturating_sub(reference);
        self.idle_ms.saturating_sub(age)
    }

    pub fn decide(&mut self, input: &IdleCheckInput<'_>) -> IdleDecision {
        let is_crazylight = input.mouse.is_some_and(|m| {
            m.backend == MouseBackendKind::Pulsar
                && is_wireless_crazylight(m.vendor_id, m.product_id)
        });
        let is_logitech = input
            .mouse
            .is_some_and(|m| m.backend == MouseBackendKind::Logitech);
        let eligible = is_crazylight || is_logitech;

        let signature = serde_json::json!([
            input.mouse.map(|m| m.backend.as_str()),
            input.mouse.map(|m| m.vendor_id),
            input.mouse.map(|m| m.product_id),
            input
                .mouse
                .and_then(|m| m.serial_number.as_deref())
                .unwrap_or(""),
            input.connection_token,
            input.target_rate,
            input.turbo_target,
            input.enabled,
            input.selection_key,
        ])
        .to_string();

        let reference_ms = input.last_input_ms.max(self.started_at_ms);
        let idle_age_ms = input.now_ms.saturating_sub(reference_ms);

        let trusted = eligible
            && input
                .connection_token
                .map(|s| !s.is_empty())
                .unwrap_or(false)
            && self.verified_signature.as_deref() == Some(signature.as_str());

        let pause = trusted && input.monitor_ready && idle_age_ms >= self.idle_ms;
        let entered_idle = pause && !self.paused;
        let resumed = !pause && self.paused;
        if entered_idle {
            self.paused_at_ms = Some(input.now_ms);
        }
        // Short idle pauses (< reverify_after_idle_ms) resume without RF re-verification
        // when the verified configuration and USB connection token are unchanged.
        let short_idle_resume = resumed
            && trusted
            && self
                .paused_at_ms
                .map(|paused_at| {
                    input.now_ms.saturating_sub(paused_at) < self.reverify_after_idle_ms
                })
                .unwrap_or(false);
        // G HUB can change a Logitech mouse's rate at any time, so that one is checked while in use.
        let skip_verification =
            is_crazylight && trusted && !pause && (!self.paused || short_idle_resume);
        if !pause {
            self.paused_at_ms = None;
        }
        self.paused = pause;

        if !pause && !skip_verification {
            self.verified_signature = None;
        }

        IdleDecision {
            pause,
            entered_idle,
            resumed,
            skip_verification,
            idle_age_ms,
            signature,
            eligible,
        }
    }
}
