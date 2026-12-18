use crate::hardware::devices::{CRAZYLIGHT_VENDOR_ID, CRAZYLIGHT_WIRELESS_PID};
use crate::hardware::runtime::{BackendError, MouseBackend};
use crate::process::matching::PollingSelection;

pub fn supports_turbo_mode(backend: &dyn MouseBackend) -> bool {
    let info = backend.device_info();
    backend.id() == "pulsar-x2-crazylight"
        && backend.capabilities().turbo_mode
        && info.vendor_id == CRAZYLIGHT_VENDOR_ID
        && info.product_id == CRAZYLIGHT_WIRELESS_PID
}

pub fn desired_turbo_target(selection: &PollingSelection, detection_enabled: bool) -> bool {
    detection_enabled
        && !selection.turbo_mode_ambiguous
        && selection
            .matched_rule
            .as_ref()
            .map(|r| r.turbo_mode)
            .unwrap_or(false)
}

pub fn apply_turbo_mode(
    backend: &mut dyn MouseBackend,
    selection: &PollingSelection,
    detection_enabled: bool,
) -> Result<Option<bool>, BackendError> {
    apply_turbo_mode_with_profile(backend, selection, detection_enabled).map(|(state, _)| state)
}

pub fn apply_turbo_mode_with_profile(
    backend: &mut dyn MouseBackend,
    selection: &PollingSelection,
    detection_enabled: bool,
) -> Result<(Option<bool>, Option<u8>), BackendError> {
    if !supports_turbo_mode(backend) {
        return Ok((None, None));
    }

    let target = desired_turbo_target(selection, detection_enabled);
    let profile_before = backend.get_active_profile()?;
    let current = backend.get_turbo_mode()?;
    let profile_after = backend.get_active_profile()?;
    if profile_after != profile_before {
        return Err(BackendError::Protocol(format!(
            "CrazyLight active profile changed from {profile_before} to {profile_after} while checking Turbo Mode"
        )));
    }
    if current == target {
        return Ok((Some(current), Some(profile_after)));
    }
    let updated = backend.set_turbo_mode(target, profile_after)?;
    Ok((Some(updated), Some(profile_after)))
}
