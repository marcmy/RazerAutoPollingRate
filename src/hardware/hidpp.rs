//! Logitech HID++ 2.0 messages, shared by the mouse scan and the Logitech backend.

use std::sync::atomic::{AtomicUsize, Ordering};

pub const LONG_REPORT: u8 = 0x11;
pub const SHORT_REPORT: u8 = 0x10;
pub const LONG_LEN: usize = 20;

/// Features, by ID. A device says at which index it has each one.
pub const ROOT: u16 = 0x0000;
pub const DEVICE_NAME: u16 = 0x0005;
pub const EXTENDED_REPORT_RATE: u16 = 0x8061;
pub const EXTENDED_DPI: u16 = 0x2202;
pub const ONBOARD_PROFILES: u16 = 0x8100;

/// `EXTENDED_REPORT_RATE` keeps one rate for the cable and another for the receiver, so a read
/// names the connection. A write always goes to the one in use.
pub const CONNECTION_WIRED: u8 = 0;
pub const CONNECTION_WIRELESS: u8 = 1;

/// `ONBOARD_PROFILES` mode in which the mouse follows the profile in its own memory and refuses
/// rate changes from the computer. Going back to it applies that profile's rate and DPI again.
pub const MODE_ONBOARD: u8 = 1;
pub const MODE_HOST: u8 = 2;

/// Rates of `EXTENDED_REPORT_RATE`, by the code it uses for them.
const EXTENDED_RATES: [u32; 7] = [125, 250, 500, 1000, 2000, 4000, 8000];

pub type Payload = [u8; 16];

pub fn extended_rate(code: u8) -> Option<u32> {
    EXTENDED_RATES.get(usize::from(code)).copied()
}

pub fn extended_rate_code(hz: u32) -> Option<u8> {
    let position = EXTENDED_RATES.iter().position(|&rate| rate == hz)?;
    u8::try_from(position).ok()
}

/// The rates in the list `EXTENDED_REPORT_RATE` answers with, lowest first.
pub fn extended_rate_list(payload: &Payload) -> Vec<u32> {
    let mask = u16::from_be_bytes([payload[0], payload[1]]);
    let offered = |(code, _): &(usize, &u32)| mask & (1 << code) != 0;
    let rates = EXTENDED_RATES.iter().enumerate().filter(offered);
    rates.map(|(_, &hz)| hz).collect()
}

/// The next of 1..=15. The count is shared by the whole process, so a late reply to an earlier
/// request is not taken for the reply to a new one. 0 marks notifications.
pub fn next_software_id() -> u8 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    (NEXT.fetch_add(1, Ordering::Relaxed) % 15) as u8 + 1
}

/// The reply's 16-byte payload, or the error code the mouse sent instead. `None` when the report
/// does not answer `request`.
pub fn parse_reply(request: &[u8; LONG_LEN], reply: &[u8]) -> Option<Result<Payload, u8>> {
    let [_, device_index, feature_index, function, ..] = *request;
    match *reply {
        [LONG_REPORT, d, i, f, ..] if [d, i, f] == [device_index, feature_index, function] => {
            let payload = reply.get(4..LONG_LEN)?;
            payload.try_into().ok().map(Ok)
        }
        [LONG_REPORT | SHORT_REPORT, d, 0xFF | 0x8F, i, f, code, ..]
            if [d, i, f] == [device_index, feature_index, function] =>
        {
            Some(Err(code))
        }
        _ => None,
    }
}
