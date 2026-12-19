//! The scan's verdict, its report and `run_scan`, against the fake device. Every private value in
//! here is made up.

mod common;

use std::time::{Duration, Instant};

use common::scan_fixtures::{collection, fake, mouse_path, target, wire_target};
use common::scripted_hid::ScriptedHid;
use razerautopollingrate::hardware::scan::report::{clean_text, redact, ScanReport, Verdict};
use razerautopollingrate::hardware::scan::wire::CancelFlag;
use razerautopollingrate::hardware::scan::{
    run_scan, HidppSummary, ProbeOutcome, ProbeResult, Protocol, ScanEvent, ScanRequest, ScanTarget,
};
use serde_json::Value;

const SERIAL: &str = "AB12CD34EF";
const USER: &str = "Planted User";
const COMPUTER: &str = "PLANTED-PC";
const REMOVED: &str = "[removed]";
const MAX_JSON: usize = 60_000;

fn request(target: ScanTarget) -> ScanRequest {
    ScanRequest {
        target,
        model_name: "Example Mouse".to_string(),
        app_version: "1.2.3".to_string(),
        windows_build: "26100".to_string(),
        already_supported: false,
        current_app_error: None,
    }
}

/// A Razer product the app doesn't list.
fn razer() -> ScanRequest {
    let col = collection(
        &mouse_path(0x1532, 0x0F0F, 0, "7&1"),
        Some(0),
        None,
        0x01,
        0x02,
    );
    request(target(0x1532, 0x0F0F, SERIAL, vec![col]))
}

fn probe(protocol: Protocol, outcome: ProbeOutcome, replies: Vec<Vec<u8>>) -> ProbeResult {
    ProbeResult {
        protocol,
        interface: Some(2),
        collection: None,
        outcome,
        replies,
        tested_on_hardware: false,
        app_has_code: false,
        hidpp: None,
    }
}

fn rate(protocol: Protocol, hz: u32) -> ProbeResult {
    probe(protocol, ProbeOutcome::Rate { hz }, Vec::new())
}

fn answered(note: &str) -> ProbeOutcome {
    ProbeOutcome::Answered {
        note: note.to_string(),
    }
}

fn failed(error: &str) -> ProbeOutcome {
    ProbeOutcome::Failed {
        error: error.to_string(),
    }
}

/// A report that doesn't depend on who runs the test.
fn report(request: &ScanRequest, probes: &[ProbeResult]) -> ScanReport {
    ScanReport::with_private_names(request, probes, &[USER.to_string(), COMPUTER.to_string()])
}

fn json(report: &ScanReport) -> Value {
    let text = report.to_json();
    assert!(text.chars().count() <= MAX_JSON, "{}", text.len());
    serde_json::from_str(&text).expect("valid JSON")
}

/// `error` as the report shows it.
fn cleaned_error(error: &str) -> String {
    let mut request = razer();
    request.current_app_error = Some(error.to_string());
    let json = json(&report(&request, &[]));
    json["currentAppError"].as_str().unwrap().to_string()
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn hex(bytes: &[u8]) -> String {
    let bytes: Vec<String> = bytes.iter().map(|b| format!("{b:02X}")).collect();
    bytes.join(" ")
}

// ---------------------------------------------------------------------------------------------
// Verdict
// ---------------------------------------------------------------------------------------------

#[test]
fn verdict_table() {
    use Protocol::{LogitechHidpp, RazerClassic, RazerHyperPolling};
    use Verdict::{IdentifiedOnly, PromisingClues, ReadyToAdd};
    let one = |outcome, reply: &[u8]| vec![probe(RazerHyperPolling, outcome, vec![reply.to_vec()])];
    let cases = [
        ("nothing tried", vec![], IdentifiedOnly),
        ("a rate", vec![rate(RazerHyperPolling, 500)], ReadyToAdd),
        (
            "a rate after a failure",
            vec![
                probe(RazerHyperPolling, ProbeOutcome::NotSupported, vec![]),
                rate(RazerClassic, 500),
            ],
            ReadyToAdd,
        ),
        (
            "the same rate twice",
            vec![rate(LogitechHidpp, 500), rate(LogitechHidpp, 500)],
            ReadyToAdd,
        ),
        (
            "different rates",
            vec![rate(LogitechHidpp, 500), rate(LogitechHidpp, 1000)],
            PromisingClues,
        ),
        ("an answer", one(answered("busy"), &[]), PromisingClues),
        (
            "not supported",
            one(ProbeOutcome::NotSupported, &[]),
            PromisingClues,
        ),
        (
            "unexpected data",
            one(ProbeOutcome::Unexpected, &[0, 0, 7]),
            PromisingClues,
        ),
        (
            "only a report ID",
            one(ProbeOutcome::Unexpected, &[5, 0, 0]),
            IdentifiedOnly,
        ),
        (
            "unexpected without data",
            vec![probe(RazerHyperPolling, ProbeOutcome::Unexpected, vec![])],
            IdentifiedOnly,
        ),
        (
            "silence",
            one(ProbeOutcome::NoReply, &[0, 7]),
            IdentifiedOnly,
        ),
        ("a failure", one(failed("x"), &[0, 7]), IdentifiedOnly),
        // Logitech replies are payloads, with no report ID in front.
        (
            "a Logitech payload",
            vec![probe(
                LogitechHidpp,
                ProbeOutcome::Unexpected,
                vec![vec![3, 0, 0]],
            )],
            PromisingClues,
        ),
    ];
    for (what, probes, expected) in cases {
        let report = report(&razer(), &probes);
        assert_eq!(report.verdict(), expected, "{what}");
        let wording = match expected {
            ReadyToAdd => "Ready to add",
            PromisingClues => "Promising clues",
            IdentifiedOnly => "Identified only",
        };
        assert!(report.summary().starts_with(wording), "{what}");
        assert_eq!(json(&report)["verdict"], wording, "{what}");
    }
}

// ---------------------------------------------------------------------------------------------
// Redaction
// ---------------------------------------------------------------------------------------------

#[test]
fn redact_blanks_every_form_of_the_serial() {
    let raw = [0xAB, 0x12, 0xCD, 0x34, 0xEF];
    let forms = [
        SERIAL.as_bytes().to_vec(),
        b"aB12cd34Ef".to_vec(),
        utf16(SERIAL),
        utf16("ab12CD34ef"),
        raw.to_vec(),
    ];
    for form in forms {
        let blank = vec!["XX"; form.len()].join(" ");
        let shown = |reply: &[&[u8]]| redact(&reply.concat(), Some(SERIAL));
        assert_eq!(shown(&[&form]), blank);
        assert_eq!(shown(&[&form, &[1, 2]]), format!("{blank} 01 02"));
        assert_eq!(shown(&[&[1, 2], &form]), format!("01 02 {blank}"));
        assert_eq!(
            shown(&[&[1], &form, &form, &[9], &form]),
            format!("01 {blank} {blank} 09 {blank}")
        );
    }
}

#[test]
fn redact_blanks_overlapping_and_cut_copies() {
    assert_eq!(redact(b"\x01ABABABA\x02", Some("ABABA")), {
        format!("01 {} 02", ["XX"; 7].join(" "))
    });
    // The reply ended, or began, in the middle of the serial.
    assert_eq!(redact(b"\x01AB12CD", Some(SERIAL)), "01 XX XX XX XX XX XX");
    assert_eq!(redact(b"CD34EF\x01", Some(SERIAL)), "XX XX XX XX XX XX 01");
    let mut cut = utf16(SERIAL);
    cut.pop();
    assert_eq!(redact(&cut, Some(SERIAL)), ["XX"; 19].join(" "));
}

/// The case of some letters changes how many bytes or characters they take.
#[test]
fn serials_are_found_whatever_their_characters() {
    for (serial, copies) in [
        ("ÄäB12x", &["ÄäB12x", "ääb12X", "ÄÄB12X"][..]),
        ("AB\u{1}12CD", &["AB\u{1}12CD", "ab\u{1}12cd", "AB12CD"]),
        (
            "Straße12",
            &["Straße12", "STRASSE12", "strasse12", "STRAẞE12"],
        ),
        ("İx12\u{212A}", &["İx12\u{212A}", "i\u{307}X12k"]),
        ("ŉab\u{200B}1", &["ŉab\u{200B}1", "ŉAB1"]),
    ] {
        for copy in copies {
            for form in [copy.as_bytes().to_vec(), utf16(copy)] {
                let blank = vec!["XX"; form.len()].join(" ");
                let shown = redact(&form, Some(serial));
                assert_eq!(shown, blank, "{serial:?} as {copy:?}");
                // Neither where it starts nor the bytes around it matter.
                for (before, after) in [(&[0x08][..], &[0x01, 0xFF][..]), (&[0xC3, 0xFF], &[])] {
                    let shown = redact(&[before, &form, after].concat(), Some(serial));
                    let expected = format!("{} {blank} {}", hex(before), hex(after));
                    assert_eq!(shown, expected.trim(), "{serial:?} as {copy:?}");
                }
            }
            let mut request = razer();
            request.target.serial_number = Some(serial.to_string());
            request.model_name = format!("Mouse {copy}, new");
            assert_eq!(
                json(&report(&request, &[]))["modelName"],
                format!("Mouse {REMOVED}, new"),
                "{serial:?} as {copy:?}"
            );
        }
    }
}

#[test]
fn a_reply_that_is_one_piece_of_the_serial_is_blanked() {
    let serial = "AB12CD34EF56GH";
    let wide = utf16(serial);
    for start in 0..=wide.len() - 16 {
        let piece = &wide[start..start + 16];
        assert_eq!(redact(piece, Some(serial)), ["XX"; 16].join(" "), "{start}");
    }
    assert_eq!(redact(b"12cd3", Some(serial)), ["XX"; 5].join(" "));
    let raw = [0x12, 0xCD, 0x34, 0xEF];
    assert_eq!(redact(&raw, Some("AB12CD34EF56")), "XX XX XX XX");
    // Too short to identify anybody, or nothing but zeros.
    assert_eq!(redact(b"12c", Some(serial)), "31 32 63");
    assert_eq!(redact(&[0; 4], Some("120000000034")), "00 00 00 00");
}

#[test]
fn a_serial_cut_inside_a_character_is_blanked() {
    for (serial, cut_at_end) in [("AB12CD34Ω9", true), ("9ΩAB12CD34", false), ("AB1Ω9", true)] {
        let omega = serial.find('Ω').unwrap();
        // The bytes up to the middle of the character, or from there on.
        let cut = |text: Vec<u8>, middle: usize| match cut_at_end {
            true => text[..middle].to_vec(),
            false => text[middle..].to_vec(),
        };
        let utf8 = cut(serial.as_bytes().to_vec(), omega + 1);
        let wide = cut(utf16(serial), 2 * omega + 1);
        for piece in [utf8, wide] {
            let blank = vec!["XX"; piece.len()].join(" ");
            assert_eq!(redact(&piece, Some(serial)), blank, "{serial}");
            for filler in [1, 2, 1015] {
                let filler = vec![0x01; filler];
                let (reply, expected) = match cut_at_end {
                    true => (
                        [&filler[..], &piece].concat(),
                        [hex(&filler), blank.clone()],
                    ),
                    false => (
                        [&piece[..], &filler].concat(),
                        [blank.clone(), hex(&filler)],
                    ),
                };
                let shown = redact(&reply, Some(serial));
                assert_eq!(shown, expected.join(" "), "{serial}");
            }
        }
    }
}

#[test]
fn pieces_of_the_serial_are_blanked_wherever_they_are() {
    let serial = "AB12CD34EF56GH";
    let check = |before: &[u8], piece: &[u8], after: &[u8], serial: &str, blanked: bool| {
        let shown = redact(&[before, piece, after].concat(), Some(serial));
        let middle = match blanked {
            true => vec!["XX"; piece.len()].join(" "),
            false => hex(piece),
        };
        let expected = format!("{} {middle} {}", hex(before), hex(after));
        assert_eq!(shown, expected.trim(), "{piece:02X?} of {serial}");
    };
    // An even and an odd number of bytes in front give UTF-16LE both alignments.
    for before in [&[0x01][..], &[0x01, 0x02]] {
        for after in [&[0x03, 0x03][..], &[0x00, 0x00], &[0x03], &[]] {
            for piece in [
                "AB12CD",
                "ab12cd34EF56",
                "2CD34E",
                "12cd34ef",
                "4EF56GH",
                serial,
            ] {
                check(before, piece.as_bytes(), after, serial, true);
                check(before, &utf16(piece), after, serial, true);
            }
            for piece in [
                [0xAB, 0x12, 0xCD, 0x34],
                [0x12, 0xCD, 0x34, 0xEF],
                [0x34, 0xEF, 0x56, 0x78],
            ] {
                check(before, &piece, after, "AB12CD34EF5678", true);
            }
        }
        // Five characters, or three raw bytes, are too few.
        for after in [&[0x03, 0x03][..], &[0x03]] {
            check(before, b"2CD34", after, serial, false);
            check(before, &utf16("2CD34"), after, serial, false);
            check(before, &[0x12, 0xCD, 0x34], after, "AB12CD34EF", false);
        }
    }
    // Padding is in the serial too, but says nothing.
    let zeros = [0; 12];
    check(&[0x01], &zeros, &[0x02], "1200000000000034", false);
    check(&[0x01], &[b'0'; 12], &[0x02], "1200000000000034", false);
}

#[test]
fn a_report_id_in_front_of_the_serial_stays() {
    for serial in [SERIAL, "ABABABABAB"] {
        for id in [0x00, 0x08] {
            let shown = redact(&[&[id][..], &utf16(serial)].concat(), Some(serial));
            assert_eq!(shown, format!("{id:02X} {}", ["XX"; 20].join(" ")));
        }
    }
}

#[test]
fn a_report_id_in_front_of_a_long_repeating_serial_stays() {
    for serial in [
        "1212121212123",
        "12345123456789",
        "000001000001234",
        "ABABABABABABAB",
    ] {
        let blanked = vec!["XX"; 2 * serial.len()].join(" ");
        let shown = redact(&[&[0][..], &utf16(serial)].concat(), Some(serial));
        assert_eq!(shown, format!("00 {blanked}"), "{serial}");
    }
    // Whether or not the mouse leaves the separators out.
    let serial = "ABABABAB-ABABAB";
    for sent in [serial, "ABABABABABABAB"] {
        let blanked = vec!["XX"; 2 * sent.len()].join(" ");
        let shown = redact(&[&[0][..], &utf16(sent)].concat(), Some(serial));
        assert_eq!(shown, format!("00 {blanked}"), "{sent}");
    }
}

#[test]
fn a_serial_without_visible_characters_is_not_looked_for() {
    assert_eq!(
        redact(&[0, 0, 0, 0, 0, 0], Some("\0\0\0\0")),
        "00 00 00 00 00 00"
    );
    assert_eq!(
        redact(&[1, 2, 3, 4], Some("\u{1}\u{2}\u{3}\u{4}")),
        "01 02 03 04"
    );
    // Nor is what is left of one without its separators.
    let serial = Some("-\u{1}\u{2}\u{3}\u{4}");
    assert_eq!(redact(&[7, 1, 2, 3, 4, 7], serial), "07 01 02 03 04 07");
}

#[test]
fn long_serials_and_many_replies_stay_fast() {
    let serial: String = (0..126u32)
        .map(|i| char::from(b'A' + (i * i % 23) as u8))
        .collect();
    // Letters of the serial all over, so that no shortcut helps.
    let reply: Vec<u8> = serial.bytes().rev().cycle().take(1024).collect();
    let replies = vec![reply; 2_000];
    let mut request = razer();
    request.target.serial_number = Some(serial);
    let started = Instant::now();
    report(
        &request,
        &[probe(Protocol::Asus, ProbeOutcome::Unexpected, replies)],
    );
    let took = started.elapsed();
    println!("took {took:?}");
    assert!(took < Duration::from_secs(10), "{took:?}");
}

#[test]
fn separators_in_the_serial_do_not_hide_its_raw_bytes() {
    for serial in ["AB-12-CD-34", "ab:12:cd:34", "AB12 CD34"] {
        let shown = redact(&[1, 0xAB, 0x12, 0xCD, 0x34, 2], Some(serial));
        assert_eq!(shown, "01 XX XX XX XX 02", "{serial}");
    }
}

#[test]
fn a_serial_is_found_without_its_separators() {
    let xx = |count| vec!["XX"; count].join(" ");
    let mut request = razer();
    for serial in [
        "AB-12-CD-34-EF",
        "ab:12:cd:34:ef",
        "AB12 CD34 EF",
        "AB-12:CD 34EF",
    ] {
        for text in [SERIAL, "ab12cd34ef", serial] {
            for sent in [text.as_bytes().to_vec(), utf16(text)] {
                let shown = redact(&[&[1, 2][..], &sent, &[3, 3]].concat(), Some(serial));
                assert_eq!(shown, format!("01 02 {} 03 03", xx(sent.len())), "{serial}");
            }
        }
        // A piece anywhere, and shorter ones where the reply begins or ends.
        for (reply, expected) in [
            (&b"\x01B12CD3\x02"[..], format!("01 {} 02", xx(6))),
            (b"\x01AB12", format!("01 {}", xx(4))),
            (b"34EF\x01", format!("{} 01", xx(4))),
            (b"\x0112CD3\x02", "01 31 32 43 44 33 02".to_string()),
        ] {
            assert_eq!(redact(reply, Some(serial)), expected, "{serial}");
        }
        request.target.serial_number = Some(serial.to_string());
        for (name, expected) in [
            ("Mouse AB12CD34EF", format!("Mouse {REMOVED}")),
            ("Mouse (ab12cd34ef) X", format!("Mouse ({REMOVED}) X")),
            ("Mouse AB12CD3", format!("Mouse {REMOVED}")),
            ("2CD34EF Mouse", format!("{REMOVED} Mouse")),
            ("Mouse B12CD34 X", "Mouse B12CD34 X".to_string()),
        ] {
            request.model_name = name.to_string();
            assert_eq!(
                json(&report(&request, &[]))["modelName"],
                expected,
                "{serial}"
            );
        }
    }
    // Too short without them.
    assert_eq!(redact(b"AB1", Some("A-B-1")), "41 42 31");
    assert_eq!(
        redact(b"\x01AB12\x02", Some("A-B-1-2")),
        format!("01 {} 02", xx(4))
    );
}

#[test]
fn raw_pieces_of_mostly_zeros_stay() {
    let reply = [0x00, 0x02, 0x1F, 0x00, 0x00, 0x00, 0x01, 0x00, 0x85];
    for (serial, raw) in [
        ("000000000001", &[0, 0, 0, 0, 0, 1][..]),
        ("0000000000010000", &[0, 0, 0, 0, 0, 1, 0, 0]),
    ] {
        assert_eq!(redact(&reply, Some(serial)), hex(&reply), "{serial}");
        let whole = redact(&[&[2][..], raw, &[0x85]].concat(), Some(serial));
        let blanked = vec!["XX"; raw.len()].join(" ");
        assert_eq!(whole, format!("02 {blanked} 85"), "{serial}");
    }
    // Two zeros are not too many.
    for piece in [[0x12, 0x00, 0x00, 0x34], [0x00, 0x00, 0x34, 0x56]] {
        let shown = redact(&[&[1][..], &piece, &[2]].concat(), Some("AB1200003456"));
        assert_eq!(shown, "01 XX XX XX XX 02");
    }
}

#[test]
fn redact_leaves_what_identifies_nobody() {
    assert_eq!(redact(&[0x00, 0xAB, 0x0F], None), "00 AB 0F");
    assert_eq!(redact(b"S12", Some("S12")), "53 31 32");
    assert_eq!(redact(&[], Some(SERIAL)), "");
    // A serial of zeros would blank the padding of every reply.
    assert_eq!(redact(&[0; 8], Some("00000000")), ["00"; 8].join(" "));
    assert_eq!(
        redact(&[7, 0, 0, 0, 0, 0], Some("000000001234")),
        "07 00 00 00 00 00"
    );
    assert_eq!(redact(b"00000000", Some("00000000")), ["XX"; 8].join(" "));
    // Fewer than six hex digits are not looked for as raw bytes.
    assert_eq!(redact(&[0xAB, 0x12], Some("AB12")), "AB 12");
}

#[test]
fn report_never_contains_planted_private_values() {
    let path =
        r"\\?\hid#vid_1532&pid_0f0f&mi_01#7&2bead5&0&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    let home = r"C:\Users\someone";
    let split = format!("{}\u{200B}{}", &SERIAL[..5], &SERIAL[5..]);
    let planted = format!(
        "x {SERIAL} {} {split} {path} {} {home}\\AppData {USER} {} y",
        SERIAL.to_lowercase(),
        path.to_uppercase(),
        COMPUTER.to_lowercase()
    );
    let raw = [0xAB, 0x12, 0xCD, 0x34, 0xEF];
    let replies = vec![
        [&[0x08][..], SERIAL.as_bytes()].concat(),
        SERIAL.to_lowercase().into_bytes(),
        [&utf16(SERIAL)[..], &[0x09], &utf16(&SERIAL.to_lowercase())].concat(),
        [&raw[..], &[0x00], &raw].concat(),
    ];

    let mut request = razer();
    request.target.product_name = Some(planted.clone());
    request.target.manufacturer = Some(planted.clone());
    request.target.collections[0].path = path.to_string();
    request.model_name = planted.clone();
    request.app_version = planted.clone();
    request.windows_build = planted.clone();
    request.current_app_error = Some(planted.clone());
    let mut logitech = probe(Protocol::LogitechHidpp, answered(&planted), replies.clone());
    logitech.hidpp = Some(HidppSummary {
        device_index: 1,
        name: Some(planted.clone()),
        features: vec![0x8060],
        features_complete: true,
    });
    let probes = [
        logitech,
        probe(Protocol::RazerClassic, failed(&planted), replies.clone()),
        probe(
            Protocol::RazerHyperPolling,
            ProbeOutcome::Rate { hz: 1000 },
            replies,
        ),
    ];
    let report = report(&request, &probes);
    let entry = report.suggested_razer_entry().expect("an entry");

    let mut secrets: Vec<String> = [
        SERIAL,
        USER,
        COMPUTER,
        "someone",
        r"c:\users",
        "2bead5",
        "hid#",
        "vid_",
        "4d1e55b2",
        r"\\?\",
    ]
    .map(str::to_string)
    .to_vec();
    secrets.push(split);
    for bytes in [
        SERIAL.as_bytes().to_vec(),
        SERIAL.to_lowercase().into_bytes(),
        utf16(SERIAL),
        utf16(&SERIAL.to_lowercase()),
        raw.to_vec(),
    ] {
        secrets.push(hex(&bytes));
        secrets.push(hex(&bytes).replace(' ', ""));
    }
    let outputs = [
        report.to_json(),
        report.to_markdown(),
        report.summary(),
        entry,
        format!("{report:?}"),
    ];
    for output in outputs {
        // Inside JSON and `Debug` every backslash is doubled.
        let seen = [
            output.to_lowercase(),
            output.to_lowercase().replace(r"\\", r"\"),
        ];
        for secret in &secrets {
            let secret = secret.to_lowercase();
            assert!(
                !seen.iter().any(|s| s.contains(&secret)),
                "{secret}: {output}"
            );
        }
    }
    assert!(report.to_json().contains("XX XX"));
}

#[test]
fn device_paths_are_removed_in_every_form() {
    let tail = "vid_1532&pid_0f0f#7&2bead5&0#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    for path in [
        format!(r"\\?\hid#{tail}"),
        format!(r"\\?\HID#{}", tail.to_uppercase()),
        format!(r"\\.\HID#{tail}\kbd"),
        format!(r"\\\\?\\hid#{tail}"),
        format!("//?/hid#{tail}"),
        format!(r"\??\hid#{tail}"),
        r"\\.\2bead5".to_string(),
        r"USB\VID_1532&PID_0F0F\2bead5".to_string(),
        r"HID\CONVERTEDDEVICE&COL01\5&2bead5&0&0000".to_string(),
        r"BTHENUM\DEV_2BEAD5000000\7&1".to_string(),
        r"\Device\HarddiskVolume3\2bead5".to_string(),
    ] {
        assert_eq!(
            cleaned_error(&format!("CreateFileW({path}) failed (Win32Error=5)")),
            format!("CreateFileW({REMOVED}) failed (Win32Error=5)"),
        );
        let probes = [probe(
            Protocol::Asus,
            failed(&format!("\"{path}\": denied")),
            vec![],
        )];
        assert_eq!(
            json(&report(&razer(), &probes))["probes"][0]["outcome"]["error"],
            format!("\"{REMOVED}\": denied")
        );
    }
    // Ordinary words stay.
    for text in ["HID ReadFile failed (Win32Error=5)", "USB/Bluetooth 1/2"] {
        assert_eq!(cleaned_error(text), text);
    }
}

#[test]
fn profile_folders_are_removed_for_any_drive_and_user() {
    for home in [
        r"C:\Users\someone",
        r"d:\USERS\Some One Else",
        r"C:\\Users\\someone",
        "C:/Users/O'Neil (work)",
        "C:\\Users\\some\u{200D}one",
        r"E:\Documents and Settings\someone",
    ] {
        assert_eq!(
            cleaned_error(&format!(r"open {home}\log.txt failed")),
            format!(r"open {REMOVED}\log.txt failed")
        );
        // Nothing says where a name with spaces ends, so too much goes rather than too little.
        assert_eq!(
            cleaned_error(&format!("in {home}")),
            format!("in {REMOVED}")
        );
    }
    assert_eq!(cleaned_error("2 users: ok"), "2 users: ok");
    for (text, expected) in [
        (r"C:\Users\jo,hn\log", r"#\log"),
        (r"C:\Users\[al]\log", r"#\log"),
        (r"C:\Users\a;b=c+d\log", r"#\log"),
        (r"C:\Users\[al]", "#"),
        (r"C:\Users\bob, code 5", "#, code 5"),
        ("C:\\Users\\bob\nfailed", "# failed"),
        (r"(\\nas01\Users\bob\log)", r"(#\log)"),
        (r"at \\\\nas01\\Users\\bob\\log", r"at #\\log"),
        (r"at //nas01/c$/Users/bob/log", "at #/log"),
        (r"D:\work\Users\bob\log", r"D:\work#\log"),
    ] {
        assert_eq!(
            cleaned_error(text),
            expected.replace('#', REMOVED),
            "{text}"
        );
    }
}

#[test]
fn user_and_computer_names_are_removed() {
    assert_eq!(
        cleaned_error("planted user on planted-pc, D:\\Profiles\\Planted User\\x"),
        format!("{REMOVED} on {REMOVED}, D:\\Profiles\\{REMOVED}\\x")
    );
    // Any name counts only where no letter or digit touches it.
    for (name, text, expected) in [
        (
            "Al",
            "al failed at C:\\al\\x (Al)",
            "# failed at C:\\#\\x (#)",
        ),
        ("J.D", "user j.d, J.D2 xJ.D J.D", "user #, J.D2 xJ.D #"),
        ("A-B", "A-B_log on a-b", "#_log on #"),
        (
            "Zed",
            "user Zed\nfailed; Zed\tnext\r\nzed",
            "user # failed; # next #",
        ),
        ("Zed", "a\u{1}Zed\u{2}b Z\u{200B}ed", "a # b #"),
        ("Z🖱\u{FE0F}d", "at z🖱\u{FE0F}D, Z🖱d", "at #, #"),
        ("Z🖱d", "at Z🖱\u{FE0F}d", "at #"),
        ("test", "fastest latest test", "fastest latest #"),
        ("razer", "razerhid.dll razer.dll", "razerhid.dll #.dll"),
        ("Straße", "in STRASSE, STRAẞE.", "in #, #."),
        // Single letters and missing names are not looked for.
        ("a", "a b", "a b"),
        ("", "a b", "a b"),
        ("\u{200B}", "a b", "a b"),
    ] {
        let mut request = razer();
        request.current_app_error = Some(text.to_string());
        let report = ScanReport::with_private_names(&request, &[], &[name.to_string()]);
        assert_eq!(
            json(&report)["currentAppError"],
            expected.replace('#', REMOVED),
            "{name:?} in {text:?}"
        );
    }
}

#[test]
fn shortening_never_leaves_part_of_a_private_value() {
    let mut request = razer();
    for padding in 0..120 {
        let padding = "-".repeat(padding);
        request.model_name = format!("{padding}{SERIAL}");
        request.target.product_name = Some(format!("{padding}\\\\?\\hid#vid_1#2bead5#"));
        let text = report(&request, &[]).to_json().to_lowercase();
        for part in ["ab12", "hid#", "2bead5", r"\\?"] {
            assert!(!text.contains(part), "{part} after {}", padding.len());
        }
    }
    // A name the mouse itself cut short, at either end.
    for (name, expected) in [
        ("Mouse AB12CD3", format!("Mouse {REMOVED}")),
        ("2CD34EF Mouse", format!("{REMOVED} Mouse")),
        ("Mouse AB1", "Mouse AB1".to_string()),
    ] {
        request.model_name = name.to_string();
        assert_eq!(json(&report(&request, &[]))["modelName"], expected);
    }
}

#[test]
fn a_model_name_that_is_part_of_the_serial_survives_inside_a_text() {
    let mut request = razer();
    request.target.serial_number = Some("VIPER12345".to_string());
    request.model_name = "Razer Viper Mini".to_string();
    request.target.product_name = Some("Viper Mini (viper12345)".to_string());
    let shown = json(&report(&request, &[]));
    assert_eq!(shown["modelName"], "Razer Viper Mini");
    assert_eq!(shown["productName"], format!("Viper Mini ({REMOVED})"));
    // Six characters in a row are enough in a reply only.
    request.target.serial_number = Some("00BASILISK99".to_string());
    request.model_name = "Razer Basilisk V3".to_string();
    request.target.product_name = Some("Basilisk".to_string());
    let shown = json(&report(&request, &[]));
    assert_eq!(shown["modelName"], "Razer Basilisk V3");
    assert_eq!(shown["productName"], "Basilisk");
}

// ---------------------------------------------------------------------------------------------
// Hostile text
// ---------------------------------------------------------------------------------------------

#[test]
fn clean_text_keeps_one_harmless_line() {
    let name = "X``` @marcmy\n# hi 🖱";
    assert_eq!(clean_text(name, 100), "X''' @\u{200B}marcmy # hi 🖱");
    assert_eq!(
        clean_text(
            "a\r\tb\u{202E}c\u{200B}d\u{2066}e\u{FEFF}f\u{2028}g\u{85}h\u{E0041}",
            100
        ),
        "a bcdef g h"
    );
    assert_eq!(clean_text("@\u{200B}x", 100), "@\u{200B}x");
    assert_eq!(clean_text("🖱🖱🖱", 2), "🖱🖱");
    // Never a bare `@` at the cut, where whatever comes next would join it.
    assert_eq!(clean_text("ab@cd", 3), "ab");
    assert_eq!(clean_text("ab@cd", 4), "ab@\u{200B}");
    assert_eq!(clean_text("abc", 0), "");
}

#[test]
fn hostile_names_stay_inside_the_report() {
    let hostile = "X``` @marcmy\n# hi 🖱 #123 ![a](http://b.example) <img src=x> ~~~";
    let mut request = razer();
    request.model_name = hostile.to_string();
    request.target.product_name = Some(hostile.to_string());
    request.target.manufacturer = Some(hostile.to_string());
    request.app_version = hostile.to_string();
    request.current_app_error = Some(hostile.to_string());
    let mut probes = vec![
        probe(Protocol::LogitechHidpp, answered(hostile), vec![]),
        probe(Protocol::RazerClassic, failed(hostile), vec![]),
    ];
    probes[0].hidpp = Some(HidppSummary {
        device_index: 0xFF,
        name: Some(hostile.to_string()),
        features: vec![],
        features_complete: false,
    });
    let report = report(&request, &probes);
    let markdown = report.to_markdown();
    assert!(!markdown.contains("@marcmy"));

    let lines: Vec<&str> = markdown.lines().collect();
    assert_eq!(
        (lines[0], lines[1], lines[2]),
        (&*report.summary(), "", "```json")
    );
    let fences: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].contains("```"))
        .collect();
    assert_eq!(fences, [2, lines.len() - 1]);
    let block = lines[3..lines.len() - 1].join("\n");
    assert_eq!(block, report.to_json());

    // In the summary the name is one code span, so none of it is live.
    let parts: Vec<&str> = lines[0].split('`').collect();
    assert_eq!(parts.len(), 3, "{}", lines[0]);
    assert!(parts[1].contains("#123") && parts[1].contains('🖱'));
    for live in ["#", "@", "<", "[", "http"] {
        assert!(
            !parts[0].contains(live) && !parts[2].contains(live),
            "{live}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Content and size
// ---------------------------------------------------------------------------------------------

#[test]
fn report_holds_the_facts() {
    let mut request = razer();
    let col = &mut request.target.collections[0];
    (col.input_len, col.output_len, col.feature_len) = (8, 0, 91);
    col.feature_ids = vec![0x00, 0x1F];
    let mut unread = col.clone();
    unread.interface = Some(1);
    unread.collection = Some(2);
    unread.read_error = Some(5);
    request.target.collections.push(unread);
    request.already_supported = true;
    let mut logitech = probe(
        Protocol::LogitechHidpp,
        answered("a note"),
        vec![vec![1, 0xAF]],
    );
    logitech.hidpp = Some(HidppSummary {
        device_index: 2,
        name: Some("Inner name".to_string()),
        features: vec![0x0001, 0x8061],
        features_complete: false,
    });
    logitech.tested_on_hardware = true;
    logitech.app_has_code = true;
    let json = json(&report(&request, &[logitech]));

    for (key, expected) in [
        ("modelName", "Example Mouse"),
        ("vendorId", "1532"),
        ("productId", "0F0F"),
        ("productName", "Test Mouse"),
        ("manufacturer", "Test Maker"),
        ("firmwareVersion", "1.02"),
        ("connection", "unknown"),
        ("appVersion", "1.2.3"),
        ("windowsBuild", "26100"),
    ] {
        assert_eq!(json[key], expected, "{key}");
    }
    assert_eq!(json["schemaVersion"], 1);
    assert_eq!(json["alreadySupported"], true);
    assert_eq!(json["repliesTrimmed"], false);

    let layout = serde_json::json!({
        "inputLength": 8, "outputLength": 0, "featureLength": 91,
        "inputReportIds": "", "outputReportIds": "", "featureReportIds": "00 1F",
    });
    assert_eq!(
        json["collections"],
        serde_json::json!([
            {"interface": 0, "collection": null, "usagePage": "0001", "usage": "0002",
             "layout": layout},
            // The same numbers, but not presented as facts.
            {"interface": 1, "collection": 2, "usagePage": "0001", "usage": "0002",
             "readError": 5, "unverifiedLayout": layout},
        ])
    );
    assert_eq!(
        json["probes"],
        serde_json::json!([{
            "protocol": "logitechHidpp", "interface": 2, "collection": null,
            "outcome": {"result": "answered", "note": "a note"},
            "testedOnHardware": true, "appHasCode": true,
            "logitech": {"deviceIndex": 2, "name": "Inner name", "features": "0001 8061",
                         "featuresComplete": false},
            "replies": ["01 AF"],
        }])
    );
}

#[test]
fn oversized_report_is_trimmed_and_still_valid_json() {
    let replies = |count: usize| vec![vec![0x5A; 1024]; count];
    let probes = [
        probe(
            Protocol::RazerHyperPolling,
            ProbeOutcome::Unexpected,
            replies(3),
        ),
        probe(
            Protocol::RazerClassic,
            ProbeOutcome::Unexpected,
            replies(2_000),
        ),
    ];
    let report = report(&razer(), &probes);
    let started = Instant::now();
    let json = json(&report);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(json["repliesTrimmed"], true);
    let kept = |i: usize| json["probes"][i]["replies"].as_array().unwrap().len();
    // The longest list gives way first, and the room there is gets used.
    assert_eq!(kept(0), 3);
    assert!((4..2_000).contains(&kept(1)));
    assert!(report.to_json().len() > MAX_JSON - 4_000);
    assert!(report.to_markdown().chars().count() < 65_536);
    assert_eq!(json["probes"][0]["replies"][0], hex(&[0x5A; 1024]));
}

#[test]
fn size_limit_holds_without_any_replies_to_drop() {
    // Backslashes double in JSON, and these are all as long as they can be.
    let long = "\\\"".repeat(5_000);
    let mut request = razer();
    request.model_name = long.clone();
    request.target.product_name = Some(long.clone());
    request.target.manufacturer = Some(long.clone());
    request.current_app_error = Some(long.clone());
    request.app_version = long.clone();
    let mut col = request.target.collections[0].clone();
    col.input_ids = (0..=255).collect();
    col.output_ids = col.input_ids.clone();
    col.feature_ids = col.input_ids.clone();
    request.target.collections = vec![col; 300];
    let mut silent = probe(Protocol::LogitechHidpp, ProbeOutcome::NoReply, vec![]);
    silent.hidpp = Some(HidppSummary {
        device_index: 1,
        name: Some(long.clone()),
        features: (0..5_000).collect(),
        features_complete: true,
    });
    let mut probes = vec![silent; 300];
    probes.push(probe(Protocol::LogitechHidpp, failed(&long), vec![]));
    probes.push(rate(Protocol::LogitechHidpp, 500));

    let report = report(&request, &probes);
    let json = json(&report);
    assert!(report.summary().chars().count() <= 600);
    let listed = json["probes"].as_array().unwrap();
    // The probe behind the verdict is the last to go, and the report says what is missing.
    assert_eq!(listed.last().unwrap()["outcome"]["hz"], 500);
    assert_eq!(listed[0]["logitech"]["featuresComplete"], false);
    assert_eq!(json["probesOmitted"], 302 - listed.len());
    let collections = json["collections"].as_array().unwrap().len();
    assert_eq!(json["collectionsOmitted"], 300 - collections);
    assert_eq!(json["repliesTrimmed"], false);
}

// ---------------------------------------------------------------------------------------------
// Summary and suggested entry
// ---------------------------------------------------------------------------------------------

#[test]
fn summary_says_untested_on_hardware() {
    const UNTESTED: &str = "untested on hardware";
    let mut tested = rate(Protocol::RazerHyperPolling, 1000);
    tested.tested_on_hardware = true;
    tested.app_has_code = true;
    let summary = |probes: &[ProbeResult]| report(&razer(), probes).summary();
    assert_eq!(
        summary(&[tested.clone()]),
        "Ready to add: `Example Mouse` (1532:0F0F). Its polling rate was read as 1000 Hz. \
         Protocol: Razer HyperPolling. The app already has code for this protocol."
    );
    for outcome in [
        ProbeOutcome::Rate { hz: 500 },
        answered("note"),
        ProbeOutcome::NotSupported,
        ProbeOutcome::Unexpected,
    ] {
        let probes = [probe(Protocol::Asus, outcome, vec![vec![0, 1]])];
        assert!(summary(&probes).contains(UNTESTED), "{probes:?}");
    }
    // It is about the protocol that gave the result, not one that only failed before it.
    let silent = probe(Protocol::RazerClassic, ProbeOutcome::NoReply, vec![]);
    assert!(!summary(&[silent, tested]).contains(UNTESTED));
}

#[test]
fn summary_claims_no_more_than_the_probes_showed() {
    for outcome in [
        answered("note"),
        ProbeOutcome::NotSupported,
        ProbeOutcome::Unexpected,
        ProbeOutcome::NoReply,
        failed("x"),
    ] {
        for reply in [vec![0, 0], vec![0, 9]] {
            let probes = [probe(Protocol::Asus, outcome.clone(), vec![reply])];
            let summary = report(&razer(), &probes).summary();
            assert!(
                !summary.contains("was read as") && !summary.contains(" Hz"),
                "{summary}"
            );
        }
    }
    let none = report(&razer(), &[]).summary();
    assert!(none.contains("none was tried"), "{none}");
    let silent = probe(Protocol::Asus, ProbeOutcome::NoReply, vec![]);
    let silent = report(&razer(), &[silent]).summary();
    assert!(silent.contains("did not reply"), "{silent}");
    let rates = [rate(Protocol::Asus, 500), rate(Protocol::Asus, 1000)];
    let both = report(&razer(), &rates).summary();
    assert!(
        both.contains("500 Hz, 1000 Hz") && both.contains("isn't clear"),
        "{both}"
    );
}

#[test]
fn suggested_entry_uses_the_answering_interface() {
    let mut request = razer();
    request.model_name = "Razer \"Odd\\ {} Mouse".to_string();
    let probes = [
        ProbeResult {
            interface: Some(0),
            ..probe(Protocol::RazerHyperPolling, ProbeOutcome::NoReply, vec![])
        },
        ProbeResult {
            interface: Some(3),
            ..rate(Protocol::RazerHyperPolling, 1000)
        },
    ];
    let entry = r#"RazerDeviceSpec {
    product_id: 0x0F0F,
    model: RazerModel::TODO_NEW_VARIANT, // placeholder: add a variant
    name: "Razer \"Odd\\ {} Mouse",
    is_8k_compatible: false, // unknown: please confirm
    interface_index: 0x03,
},"#;
    let report_ = report(&request, &probes);
    assert_eq!(report_.suggested_razer_entry().as_deref(), Some(entry));
    assert_eq!(json(&report_)["suggestedRazerEntry"], entry);

    let entry_for = |request: &ScanRequest, probe: ProbeResult| {
        report(request, &[probe]).suggested_razer_entry()
    };
    assert_eq!(
        entry_for(&request, rate(Protocol::RazerClassic, 1000)),
        None
    );
    let mut nowhere = rate(Protocol::RazerHyperPolling, 1000);
    nowhere.interface = None;
    assert_eq!(entry_for(&request, nowhere), None);
    let clue = probe(Protocol::RazerHyperPolling, answered("busy"), vec![]);
    assert_eq!(entry_for(&request, clue), None);
    // Already listed.
    request.target.product_id = 0x00C1;
    assert_eq!(
        entry_for(&request, rate(Protocol::RazerHyperPolling, 1000)),
        None
    );
}

// ---------------------------------------------------------------------------------------------
// run_scan
// ---------------------------------------------------------------------------------------------

fn events(hid: &ScriptedHid, target: &ScanTarget, cancel: &CancelFlag) -> Vec<ScanEvent> {
    let mut events = Vec::new();
    run_scan(hid, request(target.clone()), cancel, &mut |e| {
        events.push(e)
    });
    let is_last = |e: &ScanEvent| matches!(e, ScanEvent::Finished(_) | ScanEvent::Failed(_));
    assert_eq!(
        events.iter().filter(|e| is_last(e)).count(),
        1,
        "{events:?}"
    );
    assert!(is_last(events.last().unwrap()), "{events:?}");
    events
}

fn tried(events: &[ScanEvent]) -> Vec<Protocol> {
    let protocol = |event: &ScanEvent| match event {
        ScanEvent::Trying(protocol) => Some(*protocol),
        _ => None,
    };
    events.iter().filter_map(protocol).collect()
}

fn failure(events: &[ScanEvent]) -> &str {
    match events.last() {
        Some(ScanEvent::Failed(message)) => message,
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn run_scan_only_tries_the_protocols_for_that_vendor() {
    for (vid, pid, protocols) in [
        (
            0x1532,
            0x0F0F,
            &[Protocol::RazerHyperPolling, Protocol::RazerClassic][..],
        ),
        (0x046D, 0xC094, &[Protocol::LogitechHidpp]),
        (0x0B05, 0x1816, &[Protocol::Asus]),
        (0x3710, 0x0F0F, &[Protocol::PulsarNordic]),
        (0x258A, 0x0027, &[Protocol::SinoWealth]),
        (0x3794, 0xA000, &[Protocol::SinoWealth]),
        (0x1E7D, 0x2E22, &[Protocol::Roccat]),
        (0x1038, 0x1234, &[]),
    ] {
        // Only a mouse collection without reports, so that no reader has anything to wait for.
        let col = collection(&mouse_path(vid, pid, 0, "7&1"), Some(0), None, 0x01, 0x02);
        let target = target(vid, pid, SERIAL, vec![col]);
        let hid = fake(&target);
        let events = events(&hid, &target, &CancelFlag::default());
        assert_eq!(tried(&events), protocols, "{vid:04X}");
        assert_eq!(events[..2], [ScanEvent::Identified, ScanEvent::LayoutRead]);
        assert!(matches!(events.last(), Some(ScanEvent::Finished(_))));
        assert!(hid.sent().is_empty());
    }
    // Nothing is sent to an unknown brand, whatever reports it has.
    let target = wire_target(0x1038, 0x1234);
    let hid = fake(&target);
    events(&hid, &target, &CancelFlag::default());
    assert!(hid.sent().is_empty() && hid.opened().is_empty());
}

#[test]
fn run_scan_reports_the_rate_that_was_read() {
    let mut target = wire_target(0x1532, 0x0F0F);
    target.serial_number = Some(SERIAL.to_string());
    let hid = fake(&target);
    let mut reply = vec![0u8; 91];
    reply[1..11].copy_from_slice(&[2, 0x1F, 0, 0, 0, 1, 0, 0xC0, 0, 0x10]);
    reply[20..30].copy_from_slice(SERIAL.as_bytes());
    reply[89] = reply[3..89].iter().fold(0, |crc, b| crc ^ b);
    let hyper_polling = [0x00, 0x00, 0x1F, 0x00, 0x00, 0x00, 0x01, 0x00, 0xC0];
    hid.on_feature(&hyper_polling, &reply);

    let events = events(&hid, &target, &CancelFlag::default());
    let Some(ScanEvent::Finished(report)) = events.last() else {
        panic!("expected Finished, got {events:?}");
    };
    assert_eq!(report.verdict(), Verdict::ReadyToAdd);
    assert!(report.summary().contains("500 Hz"));
    let reply = &json(report)["probes"][0]["replies"][0];
    assert!(reply.as_str().unwrap().contains(&["XX"; 10].join(" ")));
}

#[test]
fn run_scan_refuses_identical_mice_before_touching_them() {
    let mut target = wire_target(0x1532, 0x0F0F);
    target.duplicate = true;
    let hid = fake(&target);
    let events = events(&hid, &target, &CancelFlag::default());
    assert_eq!(events.len(), 1);
    assert!(failure(&events).contains("Unplug one"));
    assert!(hid.sent().is_empty() && hid.opened().is_empty());
}

#[test]
fn run_scan_ends_in_a_plain_message_when_stopped() {
    let target = wire_target(0x1532, 0x0F0F);

    let cancel = CancelFlag::default();
    cancel.cancel();
    let hid = fake(&target);
    let cancelled = events(&hid, &target, &cancel);
    assert_eq!(failure(&cancelled), "The scan was cancelled.");
    assert!(hid.sent().is_empty());

    let cancel = CancelFlag::default();
    let hid = fake(&target);
    hid.cancel_on_feature_read(0x00, &cancel);
    hid.on_feature(&[0x00], &[0; 91]);
    let cancelled = events(&hid, &target, &cancel);
    assert_eq!(failure(&cancelled), "The scan was cancelled.");

    let hid = fake(&target);
    hid.fail_with(1167);
    let unplugged = events(&hid, &target, &CancelFlag::default());
    let message = failure(&unplugged);
    assert!(message.contains("Reconnect") && message.contains("try again"));
    assert!(!message.contains("Win32") && !message.contains('\\'));
}
