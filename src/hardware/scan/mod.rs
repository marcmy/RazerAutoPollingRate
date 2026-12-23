//! User-started scan that describes an unsupported mouse.
//!
//! `ScanTarget` and `ScanCollection` hold device paths and serial numbers, which must never reach
//! a report. They deliberately do not derive `Serialize`. `report.rs` makes the cleaned copies.

mod clean;
pub mod issue;
pub mod layout;
pub mod logitech;
pub mod pulsar;
pub mod razer;
pub mod report;
pub mod settings_reports;
pub mod wire;

use serde::Serialize;

use crate::hardware::devices::{CRAZYLIGHT_VENDOR_ID, RAZER_VENDOR_ID};
use crate::hardware::win_hid::HidPlatform;

use report::ScanReport;
use wire::{CancelFlag, GuardedIo, ScanIoError};

/// At most this many distinct replies are kept per step, and this many bytes of each.
const MAX_REPLIES: usize = 256;
const MAX_REPLY_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ScanConnection {
    Usb,
    Bluetooth,
    Unknown,
}

/// One top-level HID collection of the mouse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanCollection {
    /// Never serialized.
    pub path: String,
    pub interface: Option<u8>,
    pub collection: Option<u8>,
    pub usage_page: u16,
    pub usage: u16,
    pub input_len: u16,
    pub output_len: u16,
    pub feature_len: u16,
    pub input_ids: Vec<u8>,
    pub output_ids: Vec<u8>,
    pub feature_ids: Vec<u8>,
    /// `None` when the lengths and report IDs were read. Otherwise the Win32 code of the first
    /// failed read (0 when it had none), and the lengths and IDs above are not facts. Only the
    /// code is kept: error text contains the device path.
    pub read_error: Option<u32>,
}

impl ScanCollection {
    /// Vendor-specific means usage page `0xFF00` or above.
    pub fn is_vendor_specific(&self) -> bool {
        self.usage_page >= 0xFF00
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanTarget {
    pub vendor_id: u16,
    pub product_id: u16,
    pub product_name: Option<String>,
    pub manufacturer: Option<String>,
    pub firmware_version: Option<u16>,
    pub connection: ScanConnection,
    pub collections: Vec<ScanCollection>,
    /// Redaction only, never serialized.
    pub serial_number: Option<String>,
    /// Two mice with the same VID:PID are connected.
    pub duplicate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Protocol {
    RazerHyperPolling,
    RazerClassic,
    LogitechHidpp,
    PulsarNordic,
    /// Whatever settings reports the mouse declares, read without knowing what they mean.
    SettingsReports,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// A reply that passed every check and holds a polling rate.
    Rate {
        hz: u32,
    },
    /// A reply that makes sense but holds no rate.
    Answered {
        note: String,
    },
    /// A reply that failed its checks, or holds a value that means nothing.
    Unexpected,
    NotSupported,
    NoReply,
    Failed {
        error: String,
    },
}

impl ProbeOutcome {
    /// What a failed read means for one probe. Only a cancelled scan and an unplugged mouse end
    /// the whole scan, so they stay errors.
    pub(crate) fn from_error(error: ScanIoError) -> Result<Self, ScanIoError> {
        match error {
            ScanIoError::Cancelled | ScanIoError::Unplugged => Err(error),
            ScanIoError::NoReply => Ok(Self::NoReply),
            other => Ok(Self::Failed {
                error: other.to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidppSummary {
    pub device_index: u8,
    pub name: Option<String>,
    pub features: Vec<u16>,
    /// `features` holds every feature the device said it has.
    pub features_complete: bool,
    /// In Hz, for the connection in use. Empty when the device did not say.
    pub supported_rates: Vec<u32>,
    /// Whether it follows a profile in its own memory, which can block rate changes. `None` when
    /// it did not say.
    pub onboard_profile: Option<bool>,
}

/// What one protocol said on one collection. `replies` are raw and must be redacted before they
/// are reported or logged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    pub protocol: Protocol,
    pub interface: Option<u8>,
    pub collection: Option<u8>,
    pub outcome: ProbeOutcome,
    pub replies: Vec<Vec<u8>>,
    pub tested_on_hardware: bool,
    /// The app can already drive this protocol.
    pub app_has_code: bool,
    pub hidpp: Option<HidppSummary>,
}

/// Keeps `report` unless an equal one is already kept or the step has enough replies.
pub(crate) fn remember_reply(replies: &mut Vec<Vec<u8>>, report: &[u8]) {
    let report = &report[..report.len().min(MAX_REPLY_BYTES)];
    if replies.len() < MAX_REPLIES && !replies.iter().any(|kept| kept == report) {
        replies.push(report.to_vec());
    }
}

/// What to scan, and what the app knows around it. It holds private values through `target`.
#[derive(Debug, Clone)]
pub struct ScanRequest {
    pub target: ScanTarget,
    /// As the user typed it.
    pub model_name: String,
    pub app_version: String,
    pub windows_build: String,
    pub already_supported: bool,
    /// What the app's normal switching says is wrong with this mouse. Can contain device paths.
    pub current_app_error: Option<String>,
}

/// Progress of a scan. Every scan ends with exactly one `Finished` or `Failed`.
#[derive(Debug, Clone, PartialEq)]
pub enum ScanEvent {
    Identified,
    LayoutRead,
    Trying(Protocol),
    Finished(Box<ScanReport>),
    /// A message for the user, without any raw error text.
    Failed(String),
}

type Reader = fn(&mut GuardedIo<'_>, &ScanTarget) -> Result<Vec<ProbeResult>, ScanIoError>;

/// The reader for a brand, and the protocols it tries. `None` means no command may be sent.
fn reader_for(vendor_id: u16) -> Option<(&'static [Protocol], Reader)> {
    Some(match vendor_id {
        RAZER_VENDOR_ID => (
            &[Protocol::RazerHyperPolling, Protocol::RazerClassic],
            razer::probe,
        ),
        CRAZYLIGHT_VENDOR_ID => (&[Protocol::PulsarNordic], pulsar::probe),
        0x046D => (&[Protocol::LogitechHidpp], logitech::probe),
        _ => return None,
    })
}

/// Tries the known read commands for the mouse's brand, reads the settings reports it declares,
/// and reports what came back.
pub fn run_scan(
    hid: &dyn HidPlatform,
    request: ScanRequest,
    cancel: &CancelFlag,
    on_event: &mut dyn FnMut(ScanEvent),
) {
    // A read can use several collections, and here they could belong to different mice.
    if request.target.duplicate {
        let message = "Two identical mice are connected. Unplug one of them and try again.";
        on_event(ScanEvent::Failed(message.to_string()));
        return;
    }
    on_event(ScanEvent::Identified);
    on_event(ScanEvent::LayoutRead);
    let last = match collect(hid, &request.target, cancel, on_event) {
        Ok(probes) => ScanEvent::Finished(Box::new(ScanReport::new(&request, &probes))),
        Err(error) => ScanEvent::Failed(
            match error {
                ScanIoError::Cancelled => "The scan was cancelled.",
                ScanIoError::Unplugged => "The mouse was disconnected. Reconnect it and try again.",
                _ => "The scan could not be completed. Please try again.",
            }
            .to_string(),
        ),
    };
    on_event(last);
}

fn collect(
    hid: &dyn HidPlatform,
    target: &ScanTarget,
    cancel: &CancelFlag,
    on_event: &mut dyn FnMut(ScanEvent),
) -> Result<Vec<ProbeResult>, ScanIoError> {
    if cancel.is_cancelled() {
        return Err(ScanIoError::Cancelled);
    }
    let mut io = GuardedIo::new(hid, target, cancel.clone());
    let mut probes = Vec::new();
    if let Some((protocols, read)) = reader_for(target.vendor_id) {
        // One reader can try several protocols, and doesn't say when it moves on.
        for &protocol in protocols {
            on_event(ScanEvent::Trying(protocol));
        }
        probes = read(&mut io, target)?;
    }
    if settings_reports::readable(target).next().is_some() {
        on_event(ScanEvent::Trying(Protocol::SettingsReports));
        probes.extend(settings_reports::probe(&mut io, target)?);
    }
    // The user may have cancelled after the last request.
    if cancel.is_cancelled() {
        return Err(ScanIoError::Cancelled);
    }
    Ok(probes)
}
