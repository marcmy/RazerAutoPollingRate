//! The verdict, and the report that ends up in a public GitHub issue.
//!
//! `ScanReport` is built once, from cleaned copies. It never holds a device path or the serial
//! number, so nothing made from it, `Debug` output included, can show them.

use serde::Serialize;

use crate::hardware::devices::{razer_device_spec, RAZER_VENDOR_ID};

use super::{
    ProbeOutcome, ProbeResult, Protocol, ScanCollection, ScanConnection, ScanRequest, ScanTarget,
};

const SCHEMA_VERSION: u32 = 1;
/// GitHub accepts 65,536 characters, and the summary has to fit too.
const MAX_JSON_LEN: usize = 60_000;
/// For the list brackets and counters that measuring the entries one by one leaves out.
const JSON_SLACK: usize = 200;
const MAX_SUMMARY_CHARS: usize = 600;
const MAX_SUMMARY_NAME_CHARS: usize = 60;
const MAX_NAME_CHARS: usize = 100;
const MAX_VERSION_CHARS: usize = 40;
const MAX_NOTE_CHARS: usize = 500;
/// Report IDs and Logitech features listed per entry.
const MAX_LISTED: usize = 256;

/// A shorter serial number identifies nobody, and blanking it would blank unrelated data. Also
/// the shortest piece of a serial number that is blanked where a text or reply was cut.
const MIN_PRIVATE_LEN: usize = 4;
const REMOVED: &str = "[removed]";
const ZERO_WIDTH_SPACE: char = '\u{200B}';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    ReadyToAdd,
    PromisingClues,
    IdentifiedOnly,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadyToAdd => "Ready to add",
            Self::PromisingClues => "Promising clues",
            Self::IdentifiedOnly => "Identified only",
        }
    }
}

/// Every text from outside the app has been through `Cleaner::text`, and every reply through
/// `SerialForms::redact`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanReport {
    schema_version: u32,
    app_version: String,
    windows_build: String,
    model_name: String,
    #[serde(serialize_with = "hex_id")]
    vendor_id: u16,
    #[serde(serialize_with = "hex_id")]
    product_id: u16,
    product_name: Option<String>,
    manufacturer: Option<String>,
    firmware_version: Option<String>,
    connection: ScanConnection,
    already_supported: bool,
    current_app_error: Option<String>,
    /// `JsonReport` adds as much of these two as fits.
    #[serde(skip)]
    collections: Vec<Collection>,
    #[serde(skip)]
    probes: Vec<Probe>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Collection {
    interface: Option<u8>,
    collection: Option<u8>,
    #[serde(serialize_with = "hex_id")]
    usage_page: u16,
    #[serde(serialize_with = "hex_id")]
    usage: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    layout: Option<Layout>,
    /// The Win32 code of the failed read, 0 when it had none.
    #[serde(skip_serializing_if = "Option::is_none")]
    read_error: Option<u32>,
    /// Takes the place of `layout` when the read failed. Its zeros can simply mean "not read".
    #[serde(skip_serializing_if = "Option::is_none")]
    unverified_layout: Option<Layout>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Layout {
    input_length: u16,
    output_length: u16,
    feature_length: u16,
    /// Spaced hex, like the replies.
    input_report_ids: String,
    output_report_ids: String,
    feature_report_ids: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Probe {
    protocol: Protocol,
    interface: Option<u8>,
    collection: Option<u8>,
    outcome: Outcome,
    tested_on_hardware: bool,
    app_has_code: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    logitech: Option<LogitechDevice>,
    /// `JsonProbe` adds as many as fit.
    #[serde(skip)]
    replies: Vec<String>,
    /// Something other than zeros came back.
    #[serde(skip)]
    heard_data: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "result")]
enum Outcome {
    Rate { hz: u32 },
    Answered { note: String },
    Unexpected,
    NotSupported,
    NoReply,
    Failed { error: String },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct LogitechDevice {
    device_index: u8,
    name: Option<String>,
    /// Spaced hex.
    features: String,
    features_complete: bool,
}

/// What `to_json` writes: the report with as many list entries as fit.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonReport<'a> {
    verdict: &'static str,
    #[serde(flatten)]
    report: &'a ScanReport,
    suggested_razer_entry: Option<String>,
    replies_trimmed: bool,
    probes_omitted: usize,
    collections_omitted: usize,
    probes: Vec<JsonProbe<'a>>,
    collections: Vec<&'a Collection>,
}

#[derive(Serialize)]
struct JsonProbe<'a> {
    #[serde(flatten)]
    probe: &'a Probe,
    replies: &'a [String],
}

fn hex_id<S: serde::Serializer>(id: &u16, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&format_args!("{id:04X}"))
}

impl ScanReport {
    pub fn new(request: &ScanRequest, probes: &[ProbeResult]) -> Self {
        Self::with_private_names(request, probes, &current_private_names())
    }

    /// `new` with its own list of user and computer names to blank, for tests.
    #[doc(hidden)]
    pub fn with_private_names(
        request: &ScanRequest,
        probes: &[ProbeResult],
        private_names: &[String],
    ) -> Self {
        // Taken apart field by field, so that a field added later can't be overlooked here.
        let ScanRequest {
            target,
            model_name,
            app_version,
            windows_build,
            already_supported,
            current_app_error,
        } = request;
        let ScanTarget {
            vendor_id,
            product_id,
            product_name,
            manufacturer,
            firmware_version,
            connection,
            collections,
            serial_number,
            duplicate: _,
        } = target;
        let cleaner = Cleaner::new(serial_number.as_deref(), private_names);
        let name = |text: &String| cleaner.text(text, MAX_NAME_CHARS);
        Self {
            schema_version: SCHEMA_VERSION,
            app_version: cleaner.text(app_version, MAX_VERSION_CHARS),
            windows_build: cleaner.text(windows_build, MAX_VERSION_CHARS),
            model_name: name(model_name),
            vendor_id: *vendor_id,
            product_id: *product_id,
            product_name: product_name.as_ref().map(name),
            manufacturer: manufacturer.as_ref().map(name),
            // Binary-coded decimal: 0x0102 is version 1.02.
            firmware_version: firmware_version.map(|v| format!("{:x}.{:02x}", v >> 8, v & 0xFF)),
            connection: *connection,
            already_supported: *already_supported,
            current_app_error: current_app_error
                .as_ref()
                .map(|error| cleaner.text(error, MAX_NOTE_CHARS)),
            collections: collections.iter().map(Collection::new).collect(),
            probes: probes.iter().map(|p| Probe::new(p, &cleaner)).collect(),
        }
    }

    pub fn verdict(&self) -> Verdict {
        match self.rates().len() {
            0 if self.probes.iter().any(Probe::is_clue) => Verdict::PromisingClues,
            0 => Verdict::IdentifiedOnly,
            1 => Verdict::ReadyToAdd,
            _ => Verdict::PromisingClues,
        }
    }

    /// The different rates that were read, in the order they were read.
    fn rates(&self) -> Vec<u32> {
        let mut rates = Vec::new();
        for probe in &self.probes {
            if let Outcome::Rate { hz } = probe.outcome {
                if !rates.contains(&hz) {
                    rates.push(hz);
                }
            }
        }
        rates
    }

    /// Plain English, at most 600 characters. Also safe to show as Markdown: the only text in it
    /// that isn't ours is the mouse's name, which can't contain a backtick and is put in a code
    /// span.
    pub fn summary(&self) -> String {
        let name = match self.display_name() {
            Some(name) => format!("`{}`", clean_text(name, MAX_SUMMARY_NAME_CHARS)),
            None => "Unnamed mouse".to_string(),
        };
        let mut sentences = vec![
            format!(
                "{}: {name} ({:04X}:{:04X}).",
                self.verdict().as_str(),
                self.vendor_id,
                self.product_id
            ),
            self.finding(),
        ];
        sentences.extend(self.answering_protocols());
        let mut rate_probes = self.probes.iter().filter(|p| p.gave_rate()).peekable();
        if rate_probes.peek().is_some() {
            sentences.push(if rate_probes.all(|p| p.app_has_code) {
                "The app already has code for this protocol.".to_string()
            } else {
                "The app still needs code for this protocol.".to_string()
            });
        }
        if self.already_supported {
            sentences.push("The app already lists this mouse as supported.".to_string());
        }
        if self.current_app_error.is_some() {
            sentences.push("The app currently shows an error for it.".to_string());
        }
        let summary = sentences.join(" ");
        summary.chars().take(MAX_SUMMARY_CHARS).collect()
    }

    /// What the mouse's answers came to, in one sentence.
    fn finding(&self) -> String {
        let rates = self.rates();
        if let [hz] = rates[..] {
            return format!("Its polling rate was read as {hz} Hz.");
        }
        if !rates.is_empty() {
            let rates: Vec<String> = rates.iter().take(4).map(|hz| format!("{hz} Hz")).collect();
            return format!(
                "Different polling rates were read ({}), so it isn't clear which one is right.",
                rates.join(", ")
            );
        }
        let any = |wanted: fn(&Probe) -> bool| self.probes.iter().any(wanted);
        let finding = if any(|p| matches!(p.outcome, Outcome::Answered { .. })) {
            "It answered a known command, but did not give a usable polling rate."
        } else if any(|p| p.outcome == Outcome::NotSupported) {
            "It answered that it does not support a command we tried, so no polling rate was read."
        } else if any(Probe::is_clue) {
            "Data came back that the app could not make sense of, so no polling rate was read."
        } else if self.probes.is_empty() {
            "The app knows no read command that fits this mouse, so none was tried."
        } else if any(|p| p.outcome == Outcome::Unexpected) {
            "Known commands were tried, but only empty data came back."
        } else if any(|p| p.outcome == Outcome::NoReply) {
            "Known commands were tried, but it did not reply."
        } else {
            "The known commands for this brand could not be used on it."
        };
        finding.to_string()
    }

    /// Names the protocols behind the finding, and says which were never tried on real hardware.
    fn answering_protocols(&self) -> Option<String> {
        let found_rate = self.probes.iter().any(Probe::gave_rate);
        let mut names: Vec<String> = Vec::new();
        for probe in &self.probes {
            let answered = if found_rate {
                probe.gave_rate()
            } else {
                probe.is_clue()
            };
            if !answered {
                continue;
            }
            let mut name = protocol_name(probe.protocol).to_string();
            if !probe.tested_on_hardware {
                name.push_str(" (untested on hardware)");
            }
            if !names.contains(&name) {
                names.push(name);
            }
        }
        (!names.is_empty()).then(|| format!("Protocol: {}.", names.join(", ")))
    }

    /// What the user calls the mouse, or else what it calls itself.
    fn display_name(&self) -> Option<&str> {
        [Some(&self.model_name), self.product_name.as_ref()]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .find(|name| !name.is_empty())
    }

    /// Pretty-printed, at most 60,000 characters. When it would be longer, replies go first, from
    /// the longest list. Whole entries are left out only if it is too long without any replies.
    pub fn to_json(&self) -> String {
        let mut json = JsonReport {
            verdict: self.verdict().as_str(),
            report: self,
            suggested_razer_entry: self.suggested_razer_entry(),
            replies_trimmed: false,
            probes_omitted: 0,
            collections_omitted: 0,
            probes: Vec::new(),
            collections: Vec::new(),
        };
        let mut room = MAX_JSON_LEN.saturating_sub(pretty(&json).len() + JSON_SLACK);
        // Takes the room an entry needs, if there is that much.
        let mut take = |needed: usize| {
            let fits = needed <= room;
            if fits {
                room -= needed;
            }
            fits
        };

        // The most telling probes get their room first, but all stay in the order they ran in.
        let mut chosen: Vec<usize> = (0..self.probes.len()).collect();
        chosen.sort_by_key(|&i| self.probes[i].outcome.weight());
        chosen.retain(|&i| {
            let probe = &self.probes[i];
            let replies = &[];
            take(entry_len(&JsonProbe { probe, replies }))
        });
        chosen.sort_unstable();
        let probes: Vec<&Probe> = chosen.iter().map(|&i| &self.probes[i]).collect();
        let collections = self.collections.iter().filter(|c| take(entry_len(c)));
        json.collections = collections.collect();

        let mut kept: Vec<usize> = probes.iter().map(|p| p.replies.len()).collect();
        let replies = probes.iter().flat_map(|p| &p.replies);
        let mut needed: usize = replies.map(|r| reply_len(r)).sum();
        while needed > room {
            let Some(longest) = (0..kept.len()).max_by_key(|&i| kept[i]) else {
                break;
            };
            kept[longest] -= 1;
            needed -= reply_len(&probes[longest].replies[kept[longest]]);
        }

        let recorded: usize = self.probes.iter().map(|p| p.replies.len()).sum();
        json.replies_trimmed = kept.iter().sum::<usize>() < recorded;
        json.probes_omitted = self.probes.len() - probes.len();
        json.collections_omitted = self.collections.len() - json.collections.len();
        json.probes = probes
            .into_iter()
            .zip(kept)
            .map(|(probe, kept)| JsonProbe {
                probe,
                replies: &probe.replies[..kept],
            })
            .collect();
        pretty(&json)
    }

    /// The summary and a fenced JSON block. No text in the report contains a backtick or a line
    /// break, so nothing can end the block early.
    pub fn to_markdown(&self) -> String {
        format!("{}\n\n```json\n{}\n```\n", self.summary(), self.to_json())
    }

    /// Source text for `RAZER_DONGLES` in `devices.rs`, when the command the app already uses
    /// read the rate of a product it doesn't list.
    pub fn suggested_razer_entry(&self) -> Option<String> {
        if self.vendor_id != RAZER_VENDOR_ID
            || razer_device_spec(self.product_id).is_some()
            || self.verdict() != Verdict::ReadyToAdd
        {
            return None;
        }
        let (hz, interface) = self.probes.iter().find_map(|p| match p.outcome {
            Outcome::Rate { hz } if p.protocol == Protocol::RazerHyperPolling => {
                Some((hz, p.interface?))
            }
            _ => None,
        })?;
        let name = self.display_name().unwrap_or("Unnamed Razer mouse");
        let is_8k = hz == 8000;
        let lines = [
            "RazerDeviceSpec {".to_string(),
            format!("    product_id: 0x{:04X},", self.product_id),
            "    model: RazerModel::TODO_NEW_VARIANT, // placeholder: add a variant".to_string(),
            format!("    name: {name:?},"),
            format!("    is_8k_compatible: {is_8k}, // unknown: please confirm"),
            format!("    interface_index: 0x{interface:02X},"),
            "},".to_string(),
        ];
        Some(lines.join("\n"))
    }
}

impl Collection {
    fn new(col: &ScanCollection) -> Self {
        let ScanCollection {
            path: _,
            interface,
            collection,
            usage_page,
            usage,
            input_len,
            output_len,
            feature_len,
            input_ids,
            output_ids,
            feature_ids,
            read_error,
        } = col;
        let ids = |ids: &[u8]| spaced_hex(ids.iter().take(MAX_LISTED).map(|&id| Some(id)));
        let layout = Layout {
            input_length: *input_len,
            output_length: *output_len,
            feature_length: *feature_len,
            input_report_ids: ids(input_ids),
            output_report_ids: ids(output_ids),
            feature_report_ids: ids(feature_ids),
        };
        let (layout, unverified_layout) = match read_error {
            None => (Some(layout), None),
            Some(_) => (None, Some(layout)),
        };
        Self {
            interface: *interface,
            collection: *collection,
            usage_page: *usage_page,
            usage: *usage,
            layout,
            read_error: *read_error,
            unverified_layout,
        }
    }
}

impl Probe {
    fn new(result: &ProbeResult, cleaner: &Cleaner) -> Self {
        let ProbeResult {
            protocol,
            interface,
            collection,
            outcome,
            replies,
            tested_on_hardware,
            app_has_code,
            hidpp,
        } = result;
        let note = |text: &str| cleaner.text(text, MAX_NOTE_CHARS);
        let outcome = match outcome {
            ProbeOutcome::Rate { hz } => Outcome::Rate { hz: *hz },
            ProbeOutcome::Answered { note: text } => Outcome::Answered { note: note(text) },
            ProbeOutcome::Unexpected => Outcome::Unexpected,
            ProbeOutcome::NotSupported => Outcome::NotSupported,
            ProbeOutcome::NoReply => Outcome::NoReply,
            ProbeOutcome::Failed { error } => Outcome::Failed { error: note(error) },
        };
        let logitech = hidpp.as_ref().map(|device| {
            let features = device.features.iter().take(MAX_LISTED);
            let features: Vec<String> = features.map(|f| format!("{f:04X}")).collect();
            let name = device.name.as_ref();
            LogitechDevice {
                device_index: device.device_index,
                name: name.map(|name| cleaner.text(name, MAX_NAME_CHARS)),
                features: features.join(" "),
                features_complete: device.features_complete && device.features.len() <= MAX_LISTED,
            }
        });
        // The Logitech reader keeps payloads, which have no report ID in front.
        let report_id_len = usize::from(*protocol != Protocol::LogitechHidpp);
        let heard_data = |reply: &Vec<u8>| reply.iter().skip(report_id_len).any(|&b| b != 0);
        Self {
            protocol: *protocol,
            interface: *interface,
            collection: *collection,
            outcome,
            tested_on_hardware: *tested_on_hardware,
            app_has_code: *app_has_code,
            logitech,
            replies: replies.iter().map(|r| cleaner.serial.redact(r)).collect(),
            heard_data: replies.iter().any(heard_data),
        }
    }

    fn gave_rate(&self) -> bool {
        matches!(self.outcome, Outcome::Rate { .. })
    }

    /// It answered, but without a usable rate. Windows can report success and hand over nothing
    /// but zeros, which is not an answer.
    fn is_clue(&self) -> bool {
        match self.outcome {
            Outcome::Answered { .. } | Outcome::NotSupported => true,
            Outcome::Unexpected => self.heard_data,
            Outcome::Rate { .. } | Outcome::NoReply | Outcome::Failed { .. } => false,
        }
    }
}

impl Outcome {
    /// Lower is more worth keeping when not everything fits.
    fn weight(&self) -> u8 {
        match self {
            Self::Rate { .. } => 0,
            Self::Answered { .. } => 1,
            Self::NotSupported | Self::Unexpected => 2,
            Self::Failed { .. } => 3,
            Self::NoReply => 4,
        }
    }
}

fn protocol_name(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::RazerHyperPolling => "Razer HyperPolling",
        Protocol::RazerClassic => "Razer classic",
        Protocol::LogitechHidpp => "Logitech HID++",
        Protocol::Asus => "ASUS",
        Protocol::PulsarNordic => "Pulsar",
        Protocol::SinoWealth => "SinoWealth",
        Protocol::Roccat => "Roccat",
    }
}

fn pretty<T: Serialize>(value: &T) -> String {
    serde_json::to_string_pretty(value).expect("plain report data always serializes")
}

/// At least the length a list entry of the report takes up: every line is indented by four, and
/// a comma and a line break follow. A probe's reply list, once filled, adds a line.
fn entry_len<T: Serialize>(entry: &T) -> usize {
    let text = pretty(entry);
    text.len() + text.lines().count() * 4 + 2 + 8
}

/// The same for a reply: indented by eight, quoted, with a comma and a line break. Replies are
/// hex, so nothing in them is escaped.
fn reply_len(reply: &str) -> usize {
    reply.len() + 8 + 2 + 2
}

// ---------------------------------------------------------------------------------------------
// Cleaning
// ---------------------------------------------------------------------------------------------

/// Makes text from a mouse, the user or an error safe to show on one line: no control, invisible
/// or direction-changing characters, no backticks, and no working `@mentions`.
///
/// It does not remove private values. `Cleaner::text` does that first, so that shortening can't
/// leave part of one behind.
pub fn clean_text(input: &str, max_chars: usize) -> String {
    let visible: String = input.chars().filter(|&c| !is_invisible(c)).collect();
    let mut out = String::new();
    let mut room = max_chars;
    for c in visible.trim().chars() {
        let needed = if c == '@' { 2 } else { 1 };
        if needed > room {
            break;
        }
        room -= needed;
        out.push(if c == '`' { '\'' } else { c });
        if c == '@' {
            out.push(ZERO_WIDTH_SPACE);
        }
    }
    out
}

/// Control characters, and those Unicode says to ignore when they can't be shown: zero-width
/// characters, direction controls, variation selectors, fillers and tags.
fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFFB}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

/// Spaced hex, with `XX` for every byte of a copy of `serial`: as ASCII or UTF-16LE text in any
/// letter case, or as raw bytes when it is six or more hex digits.
pub fn redact(bytes: &[u8], serial: Option<&str>) -> String {
    SerialForms::new(serial).redact(bytes)
}

/// `None` stands for a blanked byte.
fn spaced_hex(bytes: impl Iterator<Item = Option<u8>>) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::new();
    for byte in bytes {
        if !out.is_empty() {
            out.push(' ');
        }
        match byte {
            Some(b) => {
                out.push(char::from(DIGITS[usize::from(b >> 4)]));
                out.push(char::from(DIGITS[usize::from(b & 0x0F)]));
            }
            None => out.push_str("XX"),
        }
    }
    out
}

/// The serial number in every form it is looked for. All empty when there is nothing to blank.
#[derive(Default)]
struct SerialForms {
    /// For text, case-folded.
    chars: Vec<char>,
    /// For replies, in ASCII lower case, each with the shortest cut-off piece to blank.
    text_bytes: Vec<(Vec<u8>, usize)>,
    raw: Option<Vec<u8>>,
}

impl SerialForms {
    fn new(serial: Option<&str>) -> Self {
        let visible = |c: &char| !is_invisible(*c);
        let serial: String = serial.unwrap_or("").chars().filter(visible).collect();
        let serial = serial.trim();
        if serial.chars().count() < MIN_PRIVATE_LEN {
            return Self::default();
        }
        let mut text_bytes = Vec::new();
        // The two differ only for letters outside ASCII.
        for text in [serial.to_lowercase(), serial.to_uppercase()] {
            let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            for (form, shortest) in [
                (text.as_bytes(), MIN_PRIVATE_LEN),
                // The last character may have lost its second byte.
                (&utf16, 2 * MIN_PRIVATE_LEN - 1),
            ] {
                let form = (form.to_ascii_lowercase(), shortest);
                if !text_bytes.contains(&form) {
                    text_bytes.push(form);
                }
            }
        }
        Self {
            chars: serial.chars().map(fold).collect(),
            text_bytes,
            raw: raw_serial(serial),
        }
    }

    fn redact(&self, bytes: &[u8]) -> String {
        let mut private = vec![false; bytes.len()];
        let lower = bytes.to_ascii_lowercase();
        for (form, shortest) in &self.text_bytes {
            mark_copies(&mut private, &lower, form);
            mark_cut_copies(&mut private, &lower, form, *shortest);
        }
        if let Some(raw) = &self.raw {
            mark_copies(&mut private, bytes, raw);
            mark_cut_copies(&mut private, bytes, raw, MIN_PRIVATE_LEN);
        }
        let shown = bytes.iter().zip(private);
        spaced_hex(shown.map(|(&byte, private)| (!private).then_some(byte)))
    }
}

/// The bytes that six or more hex digits stand for, unless they are all the same: a run of zeros
/// is no identifier, and is in almost every reply.
fn raw_serial(serial: &str) -> Option<Vec<u8>> {
    if serial.len() < 6 || !serial.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let digits = match serial.len() % 2 {
        0 => serial.to_string(),
        _ => format!("0{serial}"),
    };
    let bytes: Vec<u8> = (0..digits.len())
        .step_by(2)
        .filter_map(|i| u8::from_str_radix(&digits[i..i + 2], 16).ok())
        .collect();
    (!is_uniform(&bytes)).then_some(bytes)
}

fn is_uniform<T: PartialEq>(items: &[T]) -> bool {
    items.windows(2).all(|pair| pair[0] == pair[1])
}

/// Marks every copy of `needle`, overlapping ones included.
fn mark_copies<T: PartialEq>(private: &mut [bool], haystack: &[T], needle: &[T]) {
    let Some(first) = needle.first() else {
        return;
    };
    for (start, item) in haystack.iter().enumerate() {
        if item == first && haystack[start..].starts_with(needle) {
            private[start..start + needle.len()].fill(true);
        }
    }
}

/// Marks a copy of `needle` that runs past the end of `haystack`, or began before its start,
/// when at least `shortest` items of it are there.
fn mark_cut_copies<T: PartialEq>(
    private: &mut [bool],
    haystack: &[T],
    needle: &[T],
    shortest: usize,
) {
    for len in shortest..needle.len() {
        let (head, tail) = (&needle[..len], &needle[needle.len() - len..]);
        if haystack.ends_with(head) && !is_uniform(head) {
            private[haystack.len() - len..].fill(true);
        }
        if haystack.starts_with(tail) && !is_uniform(tail) {
            private[..len].fill(true);
        }
    }
}

/// One character in lower case, so that folded text keeps its length.
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn is_separator(c: char) -> bool {
    matches!(c, '\\' | '/')
}

/// The names of the user, their profile folder and this computer.
fn current_private_names() -> Vec<String> {
    let profile = std::env::var("USERPROFILE").unwrap_or_default();
    let folder = profile.rsplit(is_separator).next().unwrap_or_default();
    let mut names = vec![folder.to_string()];
    names.extend(["USERNAME", "COMPUTERNAME"].map(|key| std::env::var(key).unwrap_or_default()));
    names
}

/// Removes private values from text, then makes it safe to show.
struct Cleaner {
    serial: SerialForms,
    /// Case-folded.
    names: Vec<Vec<char>>,
}

impl Cleaner {
    fn new(serial: Option<&str>, private_names: &[String]) -> Self {
        let folded = |name: &String| name.trim().chars().map(fold).collect();
        Self {
            serial: SerialForms::new(serial),
            names: private_names.iter().map(folded).collect(),
        }
    }

    fn text(&self, input: &str, max_chars: usize) -> String {
        // Invisible characters go first: they could split a private value in two.
        let text: Vec<char> = input.chars().filter(|&c| !is_invisible(c)).collect();
        let folded: Vec<char> = text.iter().copied().map(fold).collect();
        // Everything is looked for in the same untouched text, so no removal hides another value.
        let mut private = vec![false; text.len()];
        mark_copies(&mut private, &folded, &self.serial.chars);
        mark_cut_copies(&mut private, &folded, &self.serial.chars, MIN_PRIVATE_LEN);
        mark_device_paths(&mut private, &folded);
        mark_profile_folders(&mut private, &folded);
        for name in &self.names {
            mark_name(&mut private, &folded, name);
        }

        let mut out = String::new();
        for (i, &c) in text.iter().enumerate() {
            if !private[i] {
                out.push(c);
            } else if i == 0 || !private[i - 1] {
                out.push_str(REMOVED);
            }
        }
        clean_text(&out, max_chars)
    }
}

/// A short name counts only as a whole word, because it can be part of any other word.
fn mark_name(private: &mut [bool], folded: &[char], name: &[char]) {
    if name.len() >= MIN_PRIVATE_LEN {
        mark_copies(private, folded, name);
        return;
    }
    let mut start = 0;
    for word in folded.split(|c| !c.is_alphanumeric()) {
        if word == name {
            private[start..start + word.len()].fill(true);
        }
        start += word.len() + 1;
    }
}

/// Marks every word that is a device path (`\\?\hid#...`, `\\.\...`) or a device instance ID
/// (`USB\VID_...`), with single, doubled or forward slashes. These never contain a space.
fn mark_device_paths(private: &mut [bool], folded: &[char]) {
    let ends_word = |c: &char| c.is_whitespace() || "\"'`(),;<>|".contains(*c);
    let mut start = 0;
    for word in folded.split(ends_word) {
        if is_device_path(word) {
            private[start..start + word.len()].fill(true);
        }
        start += word.len() + 1;
    }
}

fn is_device_path(word: &[char]) -> bool {
    // Any run of slashes counts as one backslash.
    let mut path = String::new();
    for &c in word {
        if !is_separator(c) {
            path.push(c);
        } else if !path.ends_with('\\') {
            path.push('\\');
        }
    }
    let has = |parts: &[&str]| parts.iter().any(|part| path.contains(part));
    has(&[r"\?\", r"\.\", r"\??\", r"\device\", "vid_", "vid&", "#{"])
        || (has(&[r"hid\", "hid#", r"usb\", "usb#", "bth"]) && has(&["&", "#", "dev_"]))
}

/// Marks `C:\Users\<name>` for any drive and any name, with the drive. What follows the name
/// stays. A name can contain spaces and brackets, so when no slash follows it, everything up to
/// the next character that can't be in a name is marked too.
fn mark_profile_folders(private: &mut [bool], folded: &[char]) {
    for parent in ["users", "documents and settings"] {
        let parent: Vec<char> = parent.chars().collect();
        for at in 1..folded.len() {
            if !is_separator(folded[at - 1]) || !folded[at..].starts_with(&parent) {
                continue;
            }
            let rest = &folded[at + parent.len()..];
            let slashes = rest.iter().take_while(|&&c| is_separator(c)).count();
            let in_name = |c: &&char| !"\\/\"[]:;|=,+*?<>".contains(**c);
            let name = rest[slashes..].iter().take_while(in_name).count();
            if slashes == 0 || name == 0 {
                continue;
            }
            let before = folded[..at].iter().rev();
            let mut start = at - before.take_while(|&&c| is_separator(c)).count();
            if let [.., drive, ':'] = folded[..start] {
                if drive.is_ascii_alphabetic() {
                    start -= 2;
                }
            }
            private[start..at + parent.len() + slashes + name].fill(true);
        }
    }
}
