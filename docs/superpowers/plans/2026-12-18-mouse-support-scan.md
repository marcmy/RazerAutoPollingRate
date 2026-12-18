# Mouse Support Scan Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let a user scan any mouse from Settings → Diagnostics and file a GitHub issue with enough detail to add support for it.

**Architecture:** A new `src/hardware/scan/` module holds the scan logic behind the existing `HidPlatform` trait. Every byte sent to a mouse goes through one guarded type that rejects anything not on a fixed allowlist. The scan runs on its own thread while the background worker is paused, and `src/ui/scan_view.rs` renders the steps.

**Tech Stack:** Rust 2021, `windows` 0.101, `egui` 0.38, `serde_json`. No new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-18-mouse-support-scan-design.md`

## Global Constraints

- The scan never changes a setting on an unfamiliar mouse. Only Part 3 may write a rate, only on Razer, and only after the user opts in.
- Commands go only to the device the user picked.
- Never listen on keyboard or standard mouse interfaces. "Vendor-specific" means usage page `0xFF00` or above.
- Nothing runs until the user starts a scan: no new background timers, polling or HID traffic.
- Reports never contain serial numbers, Logitech unit IDs, device paths, usernames, the computer name, other devices or running programs.
- At most three tries per command. At most 256 distinct replies per step and 1 KB per report.
- Verdict wording is exactly `Ready to add`, `Promising clues`, `Identified only`.
- Issue title is exactly `Device support: <model> (VID:PID)`, IDs as four uppercase hex digits. The label is `device-support`.
- No code from OpenRazer or Solaar (GPL). Anything adapted from libratbag or razerqdhid (both MIT) is credited in `THIRD_PARTY_NOTICES.md`.
- Protocols not tried on real hardware are reported as `untested on hardware`.
- **Gate** for every task: `cargo fmt --all -- --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings` and `cargo test --locked --workspace` all pass.
- Commits stay local. Pushing, and opening each pull request, needs the user's OK.

## Review Focus

1. **Two of the same mouse connected:** the user is asked to unplug one. Results are never mixed. (Tasks 2, 10)
2. **Mouse asleep or unplugged mid-scan:** the scan ends with "move your mouse and try again", and normal switching resumes. (Tasks 3, 9)
3. **The brand's own software talking at the same time:** its replies are never mistaken for answers to ours. (Tasks 4, 5)
4. **Backticks, `@names`, emoji or line breaks in a model or product name:** the issue displays correctly and notifies nobody. (Tasks 7, 8)
5. **A report larger than GitHub's 65,536-character limit:** recorded replies are trimmed, the report says so, and the JSON stays valid. (Task 7)

## Files

| File | Responsibility |
| --- | --- |
| `src/hardware/scan/mod.rs` | Shared types, `run_scan`, cancel flag |
| `src/hardware/scan/layout.rs` | List devices with a mouse interface, describe the picked one |
| `src/hardware/scan/wire.rs` | `GuardedIo` and the allowlist; the only code that sends |
| `src/hardware/scan/razer.rs`, `pulsar.rs`, `logitech.rs`, `vendor_tables.rs` | Known read commands (`vendor_tables.rs`: ASUS, SinoWealth, Roccat) |
| `src/hardware/scan/report.rs`, `issue.rs` | Verdict, redaction, JSON and summary; issue link |
| `src/hardware/scan/rate.rs`, `recorder.rs`, `candidates.rs` | Part 2 |
| `src/hardware/scan/switch_test.rs` | Part 3 |
| `src/app/scan_session.rs` | Pausing the worker, running the scan on its own thread |
| `src/ui/scan_view.rs` | The steps the user sees |
| `tests/mouse_scan.rs`, `tests/common/scripted_hid.rs` | Tests and the fake device |
| `.github/ISSUE_TEMPLATE/device-support.yml`, `THIRD_PARTY_NOTICES.md` | Issue form, credits |

Unless a task says otherwise, its tests go in `tests/mouse_scan.rs`.

---

## Part 1: scan, report and issue (first pull request)

### Task 1: Check the two assumptions

Throwaway code in the session scratchpad, never committed. **Needs the user** to move the Pulsar mouse and change its rate in Pulsar's software. Only Part 2 depends on the results, so Tasks 2–10 can go ahead without it.

- [ ] **Step 1: Measure raw input.** Write a small program that counts `WM_INPUT` per second for one mouse, first with a hidden window using `RIDEV_INPUTSINK`, then with a focused visible window. The user circles the mouse for 10 s in each mode at 1000 Hz, then again at the highest rate available.
- [ ] **Step 2: Listen alongside Pulsar's software.** Open the `3710:*` vendor interface (17-byte input reports) with `HidPlatform::open_input` and print every report while the user changes the rate in Pulsar's software.
- [ ] **Step 3: Record the results** in the spec under "Check first": counts per mode, and whether replies to the other program arrived.

| Result | Effect on Part 2 |
| --- | --- |
| Hidden window within 10% of focused | Task 11 uses the existing registration |
| Hidden window slower | Task 11 moves the registration to the Settings window during a measurement, then restores it |
| Focused window also wrong above 1000 Hz | `MAX_TRUSTED_HZ = 1000` in Task 11 (otherwise 8000) |
| Replies to other programs don't arrive | Task 12 drops reply recording and keeps snapshots and rate measurement. Tell the user first |

### Task 2: Describe connected mice

**Files:** Create `scan/mod.rs`, `scan/layout.rs`, `tests/mouse_scan.rs`, `tests/common/mod.rs`, `tests/common/scripted_hid.rs`. Modify `src/hardware/mod.rs`, `src/hardware/win_hid.rs`.

**Interfaces — Produces:**

```rust
// win_hid.rs: both new HidPlatform methods have a default body returning Err, so existing mocks compile
pub struct HidCollectionDetails {
    pub input_ids: Vec<u8>, pub output_ids: Vec<u8>, pub feature_ids: Vec<u8>,
    pub manufacturer: Option<String>, pub version: Option<u16>,
}
fn describe(&self, path: &str) -> Result<HidCollectionDetails, HidError>;
fn write_output_report(&self, path: &str, report: &[u8], timeout_ms: u32) -> Result<(), HidError>; // WriteFile
// New variant, returned by the two new methods and by open_input/open_feature on failure
HidError::Win32 { context: String, code: u32 }

// scan/mod.rs
pub enum ScanConnection { Usb, Bluetooth, Unknown }
pub struct ScanCollection {
    pub path: String, // never serialized
    pub interface: Option<u8>, pub collection: Option<u8>,
    pub usage_page: u16, pub usage: u16,
    pub input_len: u16, pub output_len: u16, pub feature_len: u16,
    pub input_ids: Vec<u8>, pub output_ids: Vec<u8>, pub feature_ids: Vec<u8>,
}
impl ScanCollection { pub fn is_vendor_specific(&self) -> bool }
pub struct ScanTarget {
    pub vendor_id: u16, pub product_id: u16,
    pub product_name: Option<String>, pub manufacturer: Option<String>,
    pub firmware_version: Option<u16>, pub connection: ScanConnection,
    pub collections: Vec<ScanCollection>,
    pub serial_number: Option<String>, // redaction only, never serialized
    pub duplicate: bool,
}

// scan/layout.rs
pub fn list_scan_targets(hid: &dyn HidPlatform) -> Result<Vec<ScanTarget>, HidError>;
pub fn same_device_path(a: &str, b: &str) -> bool; // ignores case and the trailing #{guid}
```

The test helper `ScriptedHid::new(Vec<ScanTarget>)` implements `HidPlatform`. `on_feature(request_prefix, reply)` and `on_output(request_prefix, replies)` script answers, `fail_with(code)` simulates a Win32 error, `sent()` returns every byte string sent, and `opened()` every path opened.

- [ ] **Step 1: Write failing tests**

```rust
fn lists_only_devices_that_have_a_mouse_collection()
// 046D:C094 (0x01/0x02 + 0xFF00/0x02) and a keyboard-only 1234:5678 -> only 046D:C094
fn groups_collections_and_parses_interface_and_collection()
// "...&MI_01&Col02#..." -> interface Some(1), collection Some(2)
fn two_identical_mice_are_flagged_as_duplicate()
// same VID:PID with the same (interface, collection) twice -> one target, duplicate == true
fn raw_input_and_setupapi_paths_match()
// "\\\\?\\HID#VID_046D&PID_C094&MI_00#7&1#{guid-a}" matches its lowercase form with another guid
```

- [ ] **Step 2:** Run `cargo test --locked --test mouse_scan`. Expected: compile error, `scan` not found.
- [ ] **Step 3: Implement.** `describe` opens with access 0 and reads report IDs with `HidP_GetButtonCaps` and `HidP_GetValueCaps`; "none" is an empty list, not an error. A path containing `{00001812-` or `{00001124-` means Bluetooth. `HidError::Win32` displays the same text as today's message, so existing diagnostics don't change.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): describe connected mice`.

### Task 3: Guarded sending

**Files:** Create `scan/wire.rs`.

**Interfaces — Produces:**

```rust
#[derive(Clone, Default)] pub struct CancelFlag(Arc<AtomicBool>); // cancel(), is_cancelled()
pub enum ScanIoError { Cancelled, NotAllowed, NoReply, Unplugged, Open(String), Transport(String) }
pub struct GuardedIo<'a> { /* hid, target, cancel, learned HID++ indexes */ }
impl<'a> GuardedIo<'a> {
    pub fn new(hid: &'a dyn HidPlatform, target: &'a ScanTarget, cancel: CancelFlag) -> Self;
    pub fn feature_get(&mut self, col: &ScanCollection, report_id: u8, len: usize) -> Result<Vec<u8>, ScanIoError>;
    pub fn feature_set(&mut self, col: &ScanCollection, request: &[u8]) -> Result<(), ScanIoError>;
    pub fn output_exchange(&mut self, col: &ScanCollection, request: &[u8], timeout: Duration,
        accept: &mut dyn FnMut(&[u8]) -> bool) -> Result<Vec<u8>, ScanIoError>;
    pub fn hidpp_request(&mut self, col: &ScanCollection, device_index: u8, feature_id: u16,
        function: u8, params: [u8; 3]) -> Result<[u8; 16], ScanIoError>;
}
```

**Allowlist.** Compare the whole request; any padding must be zero:

| Vendor:product | Kind | Allowed request |
| --- | --- | --- |
| `1532:*` | feature | `0x00` + `get_razer_report(0x1F,0x00,0xC0,0x01,0,0)`, or `0x00` + `get_razer_report(0x1F,0x00,0x8E,0x02,0x01,0)` |
| `3710:*` | output | `build_command_packet(0x0E)`, or `build_memory_read_packet(0x0000, 2)` |
| `046D:*` | output, 20 bytes, ID `0x11` | Device index `0xFF`, `0x00` or `1..=6`; only these (feature ID: functions): `0x0000`: 0, 1; `0x0001`: 0, 1; `0x0005`: 0, 1, 2; `0x8060`: 0, 1 |
| `0B05:*` except `1ACE`, `1AD7` | output | `00 12 04` + zeros, 65 bytes |
| `0B05:1ACE`, `0B05:1AD7` | output | `03 12 04` + zeros, 64 bytes |
| `258A:0027,0029,0033,0036,0051,1007` and `3794:A000` | feature | `05 11 00 00 00 00` |
| `1E7D:2E22,2DC2,2DBE,2DCB,2E24` | feature | `04 <profile 0..=4> 80` |

HID++ feature indexes differ per mouse, so `hidpp_request` takes the feature ID and looks up the index learned from that mouse's own root feature. An index not learned is `NotAllowed`. `feature_get` sends no command, but only accepts a report ID the collection declares (0 when it declares none).

- [ ] **Step 1: Write failing tests**

```rust
fn allowlist_accepts_each_documented_request_and_nothing_adjacent()
// each row: the exact request passes; a changed command byte, a nonzero padding byte, or another product ID fails
fn firmware_update_command_is_never_allowed()    // 258A:0036 feature [05,75,0,0,0,0] -> NotAllowed, sent() empty
fn unknown_vendor_can_send_nothing()             // 1038:1234 -> NotAllowed
fn hidpp_setter_is_rejected()                    // 0x8060 function 2 -> NotAllowed
fn unlearned_hidpp_index_is_rejected()
fn undeclared_feature_report_is_not_read()
fn unfamiliar_mice_use_write_file()              // Logitech, ASUS, unlisted Pulsar -> write_output_report only
fn gives_up_after_three_tries_then_reports_no_reply()
fn cancel_stops_before_the_next_send()
fn unplugged_mouse_is_reported_as_unplugged()    // Win32 codes 1167, 433, 2 -> Unplugged
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3: Implement.** Output reports use `write_output_report`, except product IDs in `PULSAR_KNOWN_DEVICES`, which keep the existing `send_output_report`. `output_exchange` opens its listeners before sending, reads the target's vendor-specific collections, and ignores replies `accept` rejects until the timeout (500 ms per try).
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): allowlisted device access`.

### Task 4: Razer and Pulsar reads

**Files:** Create `scan/razer.rs`, `scan/pulsar.rs`.

**Interfaces — Produces** (types in `scan/mod.rs`):

```rust
pub enum Protocol { RazerHyperPolling, RazerClassic, LogitechHidpp, Asus, PulsarNordic, SinoWealth, Roccat }
pub enum ProbeOutcome { Rate { hz: u32 }, Answered { note: String }, Unexpected, NotSupported, NoReply, Failed { error: String } }
pub struct HidppSummary { pub device_index: u8, pub name: Option<String>, pub features: Vec<u16> }
pub struct ProbeResult {
    pub protocol: Protocol, pub interface: Option<u8>, pub collection: Option<u8>,
    pub outcome: ProbeOutcome, pub replies: Vec<Vec<u8>>,
    pub tested_on_hardware: bool, pub app_has_code: bool,
    pub hidpp: Option<HidppSummary>,
}
pub fn probe(io: &mut GuardedIo<'_>, target: &ScanTarget) -> Vec<ProbeResult>; // razer::probe, pulsar::probe
```

**Razer:** every collection with `feature_len >= 91`. Send, wait 100 ms, read. In the 90-byte reply, byte 0 is the status: 2 OK, 1 busy (read again), 5 not supported. Bytes 6 and 7 must echo the command, and byte 88 must be the XOR of bytes 2..=87. For `0xC0` the rate is `get_rate_for_report_byte(reply[9])`. For `0x8E`, `reply[9]` is milliseconds, valid only for 1, 2, 4 and 8. Send `0x8E` only if `0xC0` gave no rate. `app_has_code` is true only for `RazerHyperPolling`.

**Pulsar:** vendor-specific collections with 17-byte input and output reports and report ID 8. Read the active profile, then 2 bytes at address 0. The rate is valid only if the second byte equals `value_complement(first)`. `tested_on_hardware` is true only for product IDs in `PULSAR_KNOWN_DEVICES`.

- [ ] **Step 1: Write failing tests**

```rust
fn razer_current_command_reads_each_rate()           // all seven rate bytes
fn razer_classic_command_reads_milliseconds()        // 8,4,2,1 -> 125,250,500,1000; 3 -> Unexpected
fn razer_reply_for_another_command_is_not_accepted() // echo 0x00/0x84 -> never Rate
fn razer_bad_checksum_and_not_supported_are_distinguished()
fn razer_busy_status_is_read_again()
fn pulsar_unknown_product_reads_rate_without_writing() // no sent() packet has command 0x07
fn pulsar_bad_complement_is_unexpected()
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement both `probe` functions.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): Razer and Pulsar reads`.

### Task 5: Logitech reads

**Files:** Create `scan/logitech.rs`.

**Interfaces — Consumes:** `GuardedIo::hidpp_request`, `ProbeResult`, `HidppSummary`. **Produces:** `logitech::probe` with the Task 4 signature.

**Request:** `[0x11, device_index, feature_index, (function << 4) | 0x0B, params.., zeros]`, 20 bytes, on a vendor-specific collection with `output_len >= 20` that declares output ID `0x11`. A reply matches only if device index, feature index and the function/software byte all echo. An error reply has feature index `0xFF` or `0x8F`, followed by the request's feature index and function byte.

**Sequence:**

1. Ping device indexes `0xFF`, `0x00`, then `1..=6`: root function 1, params `[0, 0, 0x5A]`. A live device echoes `0x5A` in the third payload byte.
2. Root function 0 finds the indexes of `0x0001`, `0x0005`, `0x8060` and `0x8061` (index 0 means absent).
3. `0x0005` function 2 must return type 3 (mouse). Skip anything else, because a receiver can also carry a keyboard. Functions 0 and 1 read the name.
4. `0x0001` functions 0 and 1 list the features.
5. `0x8060` function 1 returns milliseconds: 1, 2, 4 and 8 only.
6. If only `0x8061` exists: `Answered { note: "has the newer report-rate feature 0x8061" }`.

- [ ] **Step 1: Write failing tests**

```rust
fn hidpp_reads_rate_and_feature_list_for_a_wired_mouse()
fn hidpp_receiver_skips_the_keyboard_and_reads_the_mouse() // index 1 type 0, index 2 type 3 -> device_index 2
fn hidpp_ignores_replies_meant_for_other_software()        // software ID 0x01 reply first, then ours
fn hidpp_8061_only_is_a_clue_not_a_rate()
fn hidpp_never_reads_the_unit_id_feature()                 // 0x0003 listed but never queried
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement `logitech::probe`.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): Logitech reads`.

### Task 6: ASUS, SinoWealth and Roccat reads

**Files:** Create `scan/vendor_tables.rs`, `THIRD_PARTY_NOTICES.md` (the libratbag and razerqdhid MIT texts, and which files drew on them). Modify `src/bin/release_tools.rs` (`package_portable` adds the notices with `include_str!`) and the `[Files]` section of `installer/RazerAutoPollingRate.iss`.

**Interfaces — Produces:** `probe_asus`, `probe_sinowealth` and `probe_roccat`, each with the Task 4 signature.

ASUS offsets count from the byte after the report ID. SinoWealth and Roccat offsets include the report ID.

| Brand | Read | Rate |
| --- | --- | --- |
| ASUS | The reply must start `12 04`. `FF AA` means asleep or rejected, reported as `NoReply` | Index 0–3 → 125, 250, 500, 1000. Offset 8: `1816 18CD 1877 1845 1846 18B4 1847`. Offset 12: `1958 18E3 18E5 1A18 1A1A 1A92 1A66 1A68 195E 1960 195C 1979 1977 1947 1949 18E1 1A9B 1A03 1C56 1C57`. Offset 12, masked `& 0x07`: `1A88 1AD7`. Any other product: `Answered` |
| SinoWealth | Send the request, then read feature `0x04` (`0x06` if only that is declared). The reply must be 123–167 bytes and byte 1 must be `0x11` | Low 4 bits of byte 10: 1–4 → 125, 250, 500, 1000 |
| Roccat | Read feature 5; byte 2 is the active profile. Send `04 <profile> 80`. Read feature 4 until byte 1 is 1 (ten tries, 10 ms apart; 2 means rejected). Read feature 6; byte 2 must be that profile | Index 0–3 → 125, 250, 500, 1000, at byte 19 (`2E22 2DC2 2DBE 2DCB`) or byte 18 (`2E24`) |

- [ ] **Step 1: Write failing tests**

```rust
fn asus_listed_models_decode_and_unlisted_models_are_clues()
fn asus_sleeping_mouse_reports_no_reply()
fn sinowealth_reads_rate_and_unlisted_product_sends_nothing() // 258A:0012 -> sent() is empty
fn roccat_reads_the_profile_already_in_use()                  // active profile 3 -> sends 04 03 80
fn portable_package_contains_third_party_notices()            // beside the existing release_tools tests
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement the three functions and the packaging changes.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): ASUS, SinoWealth and Roccat reads`.

### Task 7: Verdict and report

**Files:** Create `scan/report.rs`. Modify `scan/mod.rs`.

**Interfaces — Produces:**

```rust
// scan/mod.rs
pub struct ScanRequest {
    pub target: ScanTarget, pub model_name: String,
    pub app_version: String, pub windows_build: String,
    pub already_supported: bool, pub current_app_error: Option<String>,
}
pub enum ScanEvent { Identified, LayoutRead, Trying(Protocol), Finished(Box<ScanReport>), Failed(String) }
pub fn run_scan(hid: &dyn HidPlatform, request: ScanRequest, cancel: &CancelFlag,
    on_event: &mut dyn FnMut(ScanEvent));

// scan/report.rs
pub enum Verdict { ReadyToAdd, PromisingClues, IdentifiedOnly }
pub struct ScanReport { /* schema_version: 1, the ScanRequest fields, probes: Vec<ProbeResult> */ }
impl ScanReport {
    pub fn verdict(&self) -> Verdict;
    pub fn summary(&self) -> String;     // plain English, at most 600 characters
    pub fn to_json(&self) -> String;     // camelCase, pretty-printed, at most 60_000 characters
    pub fn to_markdown(&self) -> String; // summary plus a fenced JSON block
    pub fn suggested_razer_entry(&self) -> Option<String>; // RazerDeviceSpec source text
}
pub fn clean_text(input: &str, max_chars: usize) -> String;
pub fn redact(bytes: &[u8], serial: Option<&str>) -> String; // spaced hex, "XX" where blanked
```

Rules:

- Two probes reporting different rates is `PromisingClues`.
- The suggested entry appears only for `RazerHyperPolling`, with `is_8k_compatible` marked `// unknown: please confirm`.
- `clean_text` drops control characters and line breaks, replaces backticks with `'`, and puts a zero-width space after `@`. It applies to every name and error in the report. `current_app_error` also has device paths and the user's profile folder removed.
- `redact` blanks the serial as ASCII and UTF-16LE in any letter case, and as raw bytes when it is six or more hex digits.
- Over the size limit, drop replies from the longest list first and set `"repliesTrimmed": true`.

- [ ] **Step 1: Write failing tests**

```rust
fn verdict_table()                                    // each row of the spec's table, plus disagreeing probes
fn report_never_contains_planted_private_values()
// serial "AB12CD34EF", path "\\\\?\\hid#...", "C:\\Users\\someone"; planted in names, errors and all reply encodings
fn hostile_names_stay_inside_the_report()             // "X``` @marcmy\n# hi 🖱" -> one line, no ```, no bare @marcmy
fn oversized_report_is_trimmed_and_still_valid_json() // 2,000 replies of 1 KB
fn summary_says_untested_on_hardware()
fn suggested_entry_uses_the_answering_interface()
fn run_scan_only_tries_the_protocols_for_that_vendor()
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement `report.rs` and `run_scan`.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): verdict and report`.

### Task 8: Issue form and link

**Files:** Create `.github/ISSUE_TEMPLATE/device-support.yml`, `scan/issue.rs`.

**Interfaces — Produces:**

```rust
pub const MAX_ISSUE_URL: usize = 2_000; // Task 10 raises it if testing shows that is safe
pub struct IssueLink { pub url: String, pub report_included: bool }
pub fn issue_link(report: &ScanReport) -> IssueLink;
```

Form: `name: Mouse support request`, `labels: ["device-support"]`, and fields with IDs `model` (input), `summary` (textarea) and `report` (textarea, `render: json`), all required. The link uses `template=device-support.yml`, `title`, `model`, `summary` and, if it fits, `report`. It never uses `labels=`.

- [ ] **Step 1: Write failing tests**

```rust
fn issue_link_prefills_fields_and_never_sets_labels()
fn issue_link_omits_the_report_when_too_long()    // report_included == false, url.len() <= MAX_ISSUE_URL
fn issue_link_survives_special_characters()       // "&", "#", "+", "%" and emoji round-trip when decoded
fn issue_link_is_an_allowed_external_url()        // is_allowed_external_url returns true
fn issue_form_declares_the_fields_the_link_uses() // reads the YAML text
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement the form and `issue_link`.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): issue form and link`.

### Task 9: Pause switching and run the scan

**Files:** Create `src/app/scan_session.rs`. Modify `src/app/mod.rs`, `src/app/controller.rs`.

**Interfaces — Consumes:** `run_scan`, `ScanRequest`, `ScanEvent`, `CancelFlag`. **Produces:**

```rust
// controller.rs
WorkerCommand::ScanStarted { ready: std::sync::mpsc::Sender<()> }
WorkerCommand::ScanEnded

// scan_session.rs
pub type PostWorker = Arc<dyn Fn(WorkerCommand) + Send + Sync>;
pub struct ScanPause { /* sends ScanEnded on drop */ }
impl ScanPause { pub fn begin(post: PostWorker, timeout: Duration) -> Result<Self, String>; }
pub struct ScanRunner { /* join handle, cancel flag, receiver */ } // Drop cancels and joins
impl ScanRunner {
    pub fn start(hid: &'static dyn HidPlatform, request: ScanRequest, post: PostWorker) -> Self;
    pub fn poll(&mut self) -> Vec<ScanEvent>;
    pub fn cancel(&self);
}
```

Worker rules:

- On `ScanStarted`, set `scan_active`, close HID output handles, then send `ready`.
- While `scan_active`, `run_guarded_check` returns at once and `compute_next_wait` keeps only the update-check deadline.
- On `ScanEnded`, clear `scan_active`, do the same resets as `SystemResumed`, then check.
- The scan thread calls `ScanPause::begin` with a 10 s timeout. Without a `ready`, it reports `Failed` and sends nothing to the mouse.
- On quit, the Settings window closes first, which cancels and joins the scan. Only then is `Shutdown` posted, so the Turbo Mode cleanup never overlaps a scan.

- [ ] **Step 1: Write failing tests**

```rust
fn pause_is_released_once_on_finish_error_and_cancel() // counts ScanEnded == 1 each time
fn scan_does_not_start_if_the_worker_never_confirms()  // and ScanEnded is still sent
fn unplug_mid_scan_fails_with_the_retry_message_and_releases_the_pause()
fn cancel_stops_within_one_second()
fn scan_only_opens_the_picked_device()                 // two devices present; opened() has only one's paths
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3: Implement.** Release builds use `panic = "abort"`, so don't rely on unwinding for clean-up.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): pause switching while scanning`.

### Task 10: The screens

**Files:** Create `src/ui/scan_view.rs`. Modify `src/ui/mod.rs`, `src/ui/settings_window.rs` (the card, and showing `ScanView` in place of the page while open), `src/ui/win32_host.rs` if its clipboard helper needs sharing, `src/app/controller.rs` (tap in `WM_INPUT`, build `ScanServices`), `src/hardware/raw_input.rs`, `README.md`, `CHANGELOG.md`.

**Interfaces — Consumes:** `ScanRunner`, `PostWorker`, `list_scan_targets`, `same_device_path`, `issue_link`. **Produces:**

```rust
// raw_input.rs: when disabled, costs one atomic load per packet
pub struct RawInputTap { /* enabled flag, last moved device path */ }
impl RawInputTap {
    pub fn set_enabled(&self, on: bool);
    pub fn record(&self, device_path: &str, at: Instant);
    pub fn last_moved(&self) -> Option<(String, Instant)>;
}

// scan_view.rs
pub struct ScanServices { // new argument to SettingsWindowContent::new
    pub hid: &'static dyn HidPlatform, pub post_worker: PostWorker, pub tap: Arc<RawInputTap>,
    pub app_version: String, pub windows_build: String,
    pub current_status: Arc<dyn Fn() -> RuntimeStatus + Send + Sync>,
}
pub enum ScanStep { Pick, Scanning, Review } // Part 2 adds Guided, Part 3 adds SwitchTest
pub struct ScanFlow { /* pure state, no egui */ }
impl ScanFlow { pub fn step(&self) -> ScanStep; pub fn next(&mut self); pub fn back(&mut self); pub fn cancel(&mut self); }
pub struct ScanView { /* ScanFlow, ScanRunner, text fields */ }
```

Exact copy:

- Card: `Mouse not supported?` / `Scan it and send us a report so we can add it.` / `Scan my mouse`
- Pick: `Move the mouse you want to scan.`
- Duplicate: `Two of this mouse are connected. Unplug one and try again.`
- Scanning: `Nothing on your mouse is being changed.`
- No reply or unplugged: `The mouse didn't answer. Move your mouse and try again.`
- Review: `Check this before sending. We remove your serial number where we recognise it, but recorded replies are raw data and could contain an ID we can't spot.`
- Report too long for the link: `The report is copied. Paste the report into the last box (Ctrl+V).`
- Supported mouse: `This mouse is already supported. You can still send a report if it isn't working properly.`

- [ ] **Step 1: Write failing tests**

```rust
fn flow_moves_forward_back_and_cancels()
fn next_is_blocked_until_a_mouse_and_model_name_are_given()
fn duplicate_mouse_cannot_be_scanned()
fn closing_settings_cancels_the_scan()
fn tap_records_unknown_mice_only_while_enabled()
fn current_error_is_included_only_for_the_picked_mouse() // compares detected vendor and product ID
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3: Implement.** Match the existing card style. The tap is enabled only while `ScanView` is open. Call `request_repaint_after(100 ms)` only on the Pick and Scanning steps. `Open GitHub issue` copies the JSON, then opens the link. `Copy report` and `Save to file` use `to_markdown`.
- [ ] **Step 4:** Run the gate and `cargo build --release --locked`. Expected: pass.
- [ ] **Step 5: Try it on the Pulsar mouse.** Ask the user to quit their installed copy first, and run this build with `RAPR_USER_DATA_DIR` set to a scratch folder. Confirm that the right mouse highlights, the rate matches the app's, the verdict is `Ready to add`, no private values appear, and normal switching resumes.
- [ ] **Step 6: Find the safe link length.** Open links of 2,000, 4,000 and 7,500 characters in a browser **without submitting them**. Set `MAX_ISSUE_URL` to 90% of the longest that opens correctly. The form isn't on `main` yet, so this only tests length.
- [ ] **Step 7:** Commit `feat: mouse support scan in Settings`.
- [ ] **Step 8: Ask the user** before pushing, opening the pull request, and creating the `device-support` label. After merging, check on GitHub that the live form fills in, before any release contains the button.

---

## Part 2: guided test (second pull request)

Starts after Part 1 merges. Apply the Task 1 decisions first.

### Task 11: Measure the real rate

**Files:** Create `scan/rate.rs`. Modify `raw_input.rs`, and `controller.rs` if Task 1 says so.

**Interfaces — Produces:**

```rust
pub struct RateMeasurement { pub nearest_hz: u32, pub observed_hz: f32 }
pub fn estimate_rate(timestamps_us: &[u64]) -> Option<RateMeasurement>;
impl RawInputTap { pub fn start_timing(&self, path: &str); pub fn take_timings(&self) -> Vec<u64>; } // at most 80_000
```

Method: split into 250 ms windows, drop windows with a gap over 20 ms, and take the median of the busiest quarter. It needs at least four good windows and a result within 15% of a valid rate no higher than `MAX_TRUSTED_HZ`; otherwise `None`.

- [ ] **Step 1: Write failing tests**

```rust
fn estimates_each_valid_rate_with_jitter()          // 125..=MAX_TRUSTED_HZ, ±10% interval jitter
fn pauses_do_not_lower_the_result()                 // 1000 Hz with three 300 ms stops -> 1000
fn too_little_movement_gives_none()                 // 500 ms of data -> None
fn between_two_rates_gives_none()                   // 700 Hz -> None
fn rates_above_the_trusted_limit_are_not_reported()
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement the functions above.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): measure real polling rate`.

### Task 12: Record what changes

**Files:** Create `scan/recorder.rs`.

**Interfaces — Consumes:** `GuardedIo::feature_get`, `RateMeasurement`. **Produces:**

```rust
pub struct FeatureSnapshot { pub collection: usize, pub report_id: u8, pub bytes: Vec<u8> }
pub struct ReplySeen { pub collection: usize, pub bytes: Vec<u8>, pub count: u32 }
pub struct StepRecording {
    pub requested_hz: Option<u32>, // None for the baseline
    pub measured: Option<RateMeasurement>,
    pub snapshots: [Vec<FeatureSnapshot>; 2], // start and end of the step
    pub replies: Vec<ReplySeen>, pub truncated: bool,
}
pub struct Recorder { /* listeners on vendor-specific collections only */ }
impl Recorder {
    pub fn open(io: &mut GuardedIo<'_>) -> Result<Self, ScanIoError>;
    pub fn record_step(&mut self, io: &mut GuardedIo<'_>, requested_hz: Option<u32>,
        done: &dyn Fn() -> bool) -> Result<StepRecording, ScanIoError>;
}
```

`record_step` leaves `measured` as `None`. Task 14's recording thread fills it from `RawInputTap::take_timings` and `estimate_rate`.

- [ ] **Step 1: Write failing tests**

```rust
fn recorder_never_opens_mouse_or_keyboard_collections()
fn recorder_sends_nothing()                          // sent() is empty after a full step
fn only_declared_reports_are_read()
fn repeated_replies_are_counted_once()               // same bytes 5 times -> one entry, count 5
fn reply_and_size_limits_set_truncated()             // 257 distinct replies, or a 1,025-byte report
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement `Recorder`.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): record guided test steps`.

### Task 13: Find the bytes that follow the rate

**Files:** Create `scan/candidates.rs`.

**Interfaces — Consumes:** `StepRecording`. **Produces:**

```rust
pub enum CandidateSource { Setting, Reply }
pub struct Candidate {
    pub source: CandidateSource, pub collection: usize, pub report_id: u8, pub offset: usize,
    pub values: Vec<(u32, u8)>, // requested rate, value
    pub encoding: Option<String>,
}
pub fn find_candidates(baseline: &StepRecording, steps: &[StepRecording]) -> Vec<Candidate>;
```

Rules:

- A byte qualifies if it matches in both snapshots of every step including the baseline, differs between different rates, and returns to its first value in the last step.
- For replies, ignore any seen in the baseline. Compare a first-step reply only with replies of the same collection, report ID and length that differ in at most four bytes. Skip it if a step has more than one equally close match.
- Recognised encodings: Razer code, Pulsar code, milliseconds, index from 0, index from 1. When several fit, name them all in that order, joined by ` or `. Milliseconds and Pulsar code are identical at 1000, 500 and 125 Hz, so those rates alone can't tell them apart. Candidates with a recognised encoding sort first.

- [ ] **Step 1: Write failing tests**

```rust
fn finds_the_rate_byte_among_noise()                 // a counter byte and a battery byte are not candidates
fn ignores_a_byte_that_does_not_return_to_its_first_value()
fn names_known_encodings()                           // 1000,500,125 -> 01,02,08 is "Pulsar code or milliseconds"; 08,10,40 is "Razer code"
fn finds_a_rate_in_replies()
fn fewer_than_two_different_rates_finds_nothing()
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement `find_candidates`.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): find rate candidates`.

### Task 14: Guided screens and report

**Files:** Modify `scan_view.rs`, `scan_session.rs`, `report.rs`, `scan/mod.rs`, `README.md`, `CHANGELOG.md`.

**Interfaces — Produces:** `ScanStep::Guided`, and `ScanReport.guided: Option<GuidedResult>` where `GuidedResult { skipped: bool, steps: Vec<StepRecording>, candidates: Vec<Candidate> }`.

Offered only when no probe returned a rate. Order: 3 s baseline, then 1000, 500, 125, then the first rate again. `Not available` swaps in another rate. Each step shows `Set your mouse to <n> Hz in its own software, then click Next.` and then `Keep moving the mouse in circles: <n> s left`. Recorded bytes go through `redact`. Candidates are labelled `clue`. The report notes every step where the measured and requested rates differ. Switching stays paused until the test ends.

- [ ] **Step 1: Write failing tests**

```rust
fn guided_is_offered_only_without_a_rate()
fn skipping_is_stated_in_the_report()
fn unavailable_rate_is_replaced()
fn candidates_raise_the_verdict_to_promising_clues()
fn measured_mismatch_is_reported()
fn guided_bytes_are_redacted()
fn cancel_during_a_guided_step_releases_the_pause()
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement the step, the recording thread and the report section.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5: Try it on the Pulsar mouse**, using a debug-build-only environment variable that skips the known commands so the guided test runs. **Needs the user** to change rates. Expected: at least one candidate with encoding `Pulsar code or milliseconds`. If there is none, stop and tell the user before going further.
- [ ] **Step 6:** Commit `feat: guided test for unknown mice`. Ask before pushing.

---

## Part 3: Razer switch test (third pull request)

### Task 15: Switch and restore

**Files:** Create `scan/switch_test.rs`. Modify `scan/wire.rs`.

**Interfaces — Produces:**

```rust
pub struct SwitchPermit(()); // created only by the opt-in button's handler
pub enum RestoreOutcome { Restored, Failed { original_hz: u32 } }
pub struct SwitchStep { pub requested_hz: u32, pub read_back_hz: Option<u32>, pub measured: Option<RateMeasurement> }
pub struct SwitchTestResult { pub original_hz: u32, pub steps: Vec<SwitchStep>, pub restore: RestoreOutcome }
pub fn run_switch_test(io: &mut GuardedIo<'_>, protocol: Protocol, col: &ScanCollection,
    permit: SwitchPermit, measure: &mut dyn FnMut() -> Option<RateMeasurement>,
    cancel: &CancelFlag) -> Result<SwitchTestResult, ScanIoError>;
```

Writes join the allowlist only while a permit is held, and only for `1532:*`:

- `RazerHyperPolling`: the existing two-stage `0x40` write. Rates 125, 500, 1000, 2000, 4000, 8000.
- `RazerClassic`: `get_razer_report(0x1F,0x00,0x0E,0x02,0x01,ms)`. Rates 125, 250, 500, 1000.

A rate the mouse rejects is recorded and the test goes on. Two transport failures in a row stop it. Restoring gets three tries, is checked by reading back, and ignores the cancel flag.

- [ ] **Step 1: Write failing tests**

```rust
fn writes_are_refused_without_a_permit()
fn every_rate_is_tried_and_the_original_restored()
fn original_is_restored_after_cancel_error_and_rejected_rate()
fn failed_restore_reports_the_original_rate()
fn no_test_starts_if_the_original_rate_cannot_be_read() // sent() has no write
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement `run_switch_test`.
- [ ] **Step 4:** Run the gate. Expected: pass.
- [ ] **Step 5:** Commit `feat(scan): Razer switch test`.

### Task 16: Switch test screen

**Files:** Modify `scan_view.rs`, `scan_session.rs`, `report.rs`, `controller.rs`, `README.md`, `CHANGELOG.md`.

**Interfaces — Consumes:** `run_switch_test`. **Produces:** `ScanStep::SwitchTest`, `ScanReport.switch_test: Option<SwitchTestResult>`.

Offered only after a Razer rate read, and off by default. `measure` collects 3 s of movement through `RawInputTap` and returns `estimate_rate`; `None` is fine. Exact copy:

- Warning: `This changes your mouse's polling rate for a few seconds, then puts it back. If the app is closed by force during the test, your mouse keeps the last rate tried.`
- Failure: `We couldn't put your polling rate back. It was <n> Hz. Set it again in Razer Synapse.`

Quitting the app waits up to 5 s for the restore before the worker shuts down. A measured rate that disagrees with the rate read back lowers the verdict to `Promising clues`.

- [ ] **Step 1: Write failing tests**

```rust
fn switch_test_is_off_by_default_and_razer_only()
fn closing_settings_restores_the_rate()
fn quitting_waits_for_the_restore()
fn failed_restore_is_shown_and_reported()
fn measured_disagreement_lowers_ready_to_add()
```

- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement the step and the report section.
- [ ] **Step 4:** Run the gate and `cargo build --release --locked`. Expected: pass.
- [ ] **Step 5:** Commit `feat: optional Razer switch test`. No Razer mouse is available here, so the pull request must say this was tested only against a fake device. Ask before pushing.
