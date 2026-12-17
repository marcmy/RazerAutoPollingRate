use crate::hardware::devices::{is_wired_crazylight, CRAZYLIGHT_VENDOR_ID};
use crate::hardware::discovery::DiscoverySummary;
use crate::hardware::runtime::{BackendError, MouseBackend};
use crate::hardware::win_usb_enum::UsbDeviceSummary;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrazyLightProbeInfo {
    pub product_id: u16,
    pub active_profile: u8,
    pub polling_rate: u32,
    pub battery_percent: Option<u8>,
    pub charging: Option<bool>,
    pub voltage_mv: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupProbeResult {
    pub unknown_pulsar: Vec<UsbDeviceSummary>,
    pub probe: Option<CrazyLightProbeInfo>,
    pub error: Option<String>,
}

/// Read-only CrazyLight startup probe: never enables writes, never sends commands to unknown PIDs,
/// prefers wired identity ahead of wireless receiver when both are present.
pub fn run_crazylight_probe<F>(
    devices: &[UsbDeviceSummary],
    mut create_backend: F,
    mut log: impl FnMut(&str),
) -> StartupProbeResult
where
    F: FnMut(u16, Option<String>) -> Result<Box<dyn MouseBackend>, BackendError>,
{
    let summary = DiscoverySummary::classify(devices);
    for unknown in &summary.unknown_pulsar {
        log(&format!(
            "Detected unsupported Pulsar USB device {:04x}:{:04x}; skipping protocol traffic",
            unknown.vendor_id, unknown.product_id
        ));
    }

    let chosen = summary
        .known_crazylight
        .iter()
        .find(|d| is_wired_crazylight(d.vendor_id, d.product_id))
        .or_else(|| summary.known_crazylight.first());

    let Some(target) = chosen else {
        return StartupProbeResult {
            unknown_pulsar: summary.unknown_pulsar,
            probe: None,
            error: None,
        };
    };

    let mut backend = match create_backend(target.product_id, target.serial_number.clone()) {
        Ok(b) => b,
        Err(err) => {
            let msg = format!("CrazyLight probe failed: {err}");
            log(&msg);
            return StartupProbeResult {
                unknown_pulsar: summary.unknown_pulsar,
                probe: None,
                error: Some(msg),
            };
        }
    };

    let res = (|| -> Result<CrazyLightProbeInfo, BackendError> {
        backend.discover()?;
        backend.open()?;
        let active_profile = backend.get_active_profile()?;
        let polling_rate = backend.get_polling_rate()?;
        let batt = backend.get_battery_status().ok();
        Ok(CrazyLightProbeInfo {
            product_id: target.product_id,
            active_profile,
            polling_rate,
            battery_percent: batt.as_ref().map(|b| b.battery_percent),
            charging: batt.as_ref().map(|b| b.charging),
            voltage_mv: batt.as_ref().and_then(|b| b.voltage_mv),
        })
    })();
    backend.close();

    match res {
        Ok(info) => {
            log(&format!(
                "CrazyLight read-only probe succeeded ({:04x}:{:04x}): profile {}, {} Hz",
                CRAZYLIGHT_VENDOR_ID, info.product_id, info.active_profile, info.polling_rate
            ));
            StartupProbeResult {
                unknown_pulsar: summary.unknown_pulsar,
                probe: Some(info),
                error: None,
            }
        }
        Err(err) => {
            let msg = format!("CrazyLight probe failed: {err}");
            log(&msg);
            StartupProbeResult {
                unknown_pulsar: summary.unknown_pulsar,
                probe: None,
                error: Some(msg),
            }
        }
    }
}

pub fn choose_validation_target(
    original_rate: u32,
    requested_target: Option<u32>,
) -> Result<u32, BackendError> {
    if let Some(target) = requested_target {
        if target == original_rate {
            return Err(BackendError::Protocol(format!(
                "Requested validation target {target} Hz matches original rate {original_rate} Hz"
            )));
        }
        return Ok(target);
    }
    Ok(if original_rate == 1000 { 8000 } else { 1000 })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteValidationResult {
    pub original_profile: u8,
    pub original_rate: u32,
    pub target_rate: u32,
    pub restored_rate: u32,
}

/// Hardware-validated polling write & guaranteed restore (with strict profile-drift protection).
pub fn validate_crazylight_polling_write(
    backend: &mut dyn MouseBackend,
    requested_target: Option<u32>,
) -> Result<WriteValidationResult, BackendError> {
    let mut opened = false;
    let mut write_attempted = false;
    let mut original_profile: Option<u8> = None;
    let mut original_rate: Option<u32> = None;
    let mut target_rate = 0u32;

    let primary_result: Result<(), BackendError> = (|| {
        backend.discover()?;
        backend.open()?;
        opened = true;

        let orig_prof = backend.get_active_profile()?;
        let orig_rate = backend.get_polling_rate()?;
        original_profile = Some(orig_prof);
        original_rate = Some(orig_rate);

        target_rate = choose_validation_target(orig_rate, requested_target)?;

        // Set write_attempted BEFORE sending write so restore still runs if transport fails post-send.
        write_attempted = true;
        let written = backend.set_polling_rate(target_rate)?;
        if written != target_rate {
            return Err(BackendError::Protocol(format!(
                "Target validation readback {written} Hz != {target_rate} Hz"
            )));
        }
        let after_profile = backend.get_active_profile()?;
        if after_profile != orig_prof {
            return Err(BackendError::Protocol(format!(
                "Active profile changed from {orig_prof} to {after_profile} after writing target rate"
            )));
        }
        Ok(())
    })();

    let mut restore_error: Option<String> = None;
    let mut restored_rate = original_rate.unwrap_or(0);

    if opened && write_attempted {
        if let (Some(orig_prof), Some(orig_rate)) = (original_profile, original_rate) {
            match backend.get_active_profile() {
                Ok(current_prof) if current_prof != orig_prof => {
                    restore_error = Some(format!(
                        "Refusing to restore {orig_rate} Hz because active profile changed from {orig_prof} to {current_prof}"
                    ));
                }
                Ok(_) => match backend.set_polling_rate(orig_rate) {
                    Ok(actual) => {
                        restored_rate = actual;
                        if let Ok(final_prof) = backend.get_active_profile() {
                            if final_prof != orig_prof {
                                restore_error = Some(format!(
                                    "Active profile changed from {orig_prof} to {final_prof} during restore"
                                ));
                            }
                        }
                    }
                    Err(err) => {
                        restore_error = Some(format!("Restore write failed: {err}"));
                    }
                },
                Err(err) => {
                    restore_error = Some(format!(
                        "Unable to confirm active profile before restore: {err}"
                    ));
                }
            }
        }
    }

    if opened {
        backend.close();
    }

    match (primary_result, restore_error) {
        (Ok(()), None) => Ok(WriteValidationResult {
            original_profile: original_profile.unwrap_or(1),
            original_rate: original_rate.unwrap_or(0),
            target_rate,
            restored_rate,
        }),
        (Err(primary), Some(restore_msg)) => {
            Err(BackendError::Protocol(format!("{primary}; {restore_msg}")))
        }
        (Err(primary), None) => Err(primary),
        (Ok(()), Some(restore_msg)) => Err(BackendError::Protocol(restore_msg)),
    }
}
