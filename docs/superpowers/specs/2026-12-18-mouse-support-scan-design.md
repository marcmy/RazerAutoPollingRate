# Mouse support scan: design

Date: 2026-12-18
Status: approved 2026-12-18. Details corrected the same day while planning; see "Corrections" at the end.

## Intent

Someone with an unsupported mouse should be able to run a scan inside the app and file a GitHub issue that says enough to add their model. The maintainer should not need to own the mouse, or go back and forth with the reporter to learn the basics.

Decided by the maintainer:

- It covers **any brand**, not only Razer and Pulsar.
- It uses **known read commands first, then a guided test** when those don't answer (approach B below).
- The result becomes an issue on `marcmy/RazerAutoPollingRate`.

Items marked **(my call)** were chosen while writing this and are open to change.

## Goals

- A non-technical user can finish without instructions from us.
- Every report ends in one of three verdicts, so issues can be sorted at a glance.
- The scan never changes a setting on an unfamiliar mouse.
- The user sees everything that will be sent before it leaves the PC.
- No background cost. Nothing here runs until the user starts a scan.

## Non-goals

- Adding support for a new brand. A report is the input to that work; each new protocol still needs its own code and someone with the mouse to test it.
- Recording the commands that other software sends to the mouse. That needs a capture driver.
- Posting issues automatically, accounts, tokens or a server.
- Scanning keyboards, headsets or other devices.

## What would make this a failure

- A scan changes or breaks someone's mouse.
- A report leaks a serial number, username or unrelated device.
- Issues arrive that look complete but mislead us, such as a guess presented as fact.

## Approaches considered

| | What it does | Trade-off |
| --- | --- | --- |
| A. Known commands only | One click: identify the mouse, try read-only commands for its brand | Quick and safe, but little beyond IDs for an unknown brand |
| **B. A plus a guided test (chosen)** | If A doesn't get the rate, the user changes the rate in the brand's own software while the scan watches | A few minutes of the user's time. Sees the mouse's replies, not the commands sent to it, so some reports are clues rather than answers |
| C. Full USB recording | Records exact commands | Needs an admin-installed driver, and can record keystrokes from other devices |

C stays a manual request to one willing person when B isn't enough.

## What the user sees

A new card in Settings → Diagnostics, above "Diagnostic logging":

```
Mouse not supported?
Scan it and send us a report so we can add it.
[ Scan my mouse ]
```

The button opens a step-by-step view in the same Settings window, with Back and Cancel on each step.

```
1  Pick your mouse            Move the mouse you want to scan.
   ( ) Logitech G Pro X        046D:C094   <- moving
   ( ) Razer Basilisk V3       1532:0099
   Model name: [______________________]

2  Scanning                   Nothing on your mouse is being changed.
   [x] Identified   [x] Read its layout   [ ] Trying known commands

3  Guided test (if needed)    Set your mouse to 500 Hz in its own
                              software, then click Next.
                              Keep moving the mouse in circles: 3 s left

4  Review                     Verdict: Promising clues
   [ full report, scrollable, read-only ]
   [ Open GitHub issue ]  [ Copy report ]  [ Save to file ]
```

- The list shows every connected device with a mouse interface, and highlights the one that is moving.
- If the picked mouse is already supported, the app says so and still allows a report. It includes the app's current error for that mouse. This helps with cases like issue #171. **(my call)**
- Step 3 can be skipped, for example when the user doesn't have the brand's software. The report says it was skipped.

## Step 2: the scan

**Identify.** Vendor and product ID, product and manufacturer names, firmware version, and wired, receiver or Bluetooth where Windows reveals it.

**Layout.** For each interface of the picked device: interface and collection number, usage page and usage, input/output/feature report sizes, and the report IDs it declares. The current enumeration already returns most of this; report IDs, manufacturer and firmware version are new.

**Known commands.** These are sent only to the picked device, and only under the rule for its brand:

| Brand | Sent when | What it reads |
| --- | --- | --- |
| Razer (`1532`) | Any product ID | Current command (class `0x00`, ID `0xC0`), then the one the Basilisk V3 uses (`0x00`/`0x8E`), on each interface with a 90-byte feature report |
| Logitech (`046D`) | Any product ID with an HID++ interface | Device type, name and feature list, then report rate (`0x8060`). The newer `0x8061` is noted but not read |
| ASUS (`0B05`) | Any product ID with the vendor interface | Settings (`0x0412`). The rate is decoded only for models libratbag lists |
| Pulsar (`3710`) | Any product ID with the same report shape as the CrazyLight | Active profile and stored rate |
| SinoWealth (`258A`) and Roccat (`1E7D`) | Only product IDs listed in libratbag | Configuration report |
| Everything else, including SteelSeries | Never | Goes to the guided test |

Notes on that table:

- "Read" commands still send a request to the mouse. The wording in the app says no settings are changed, not that nothing is sent.
- Today the app deliberately sends nothing to unknown Pulsar models. This changes that only for a mouse the user picked and asked to scan. **(my call)**
- SinoWealth chips are used in many unrelated products, which is why those commands are limited to exact models. libratbag's SteelSeries code can set the rate but not read it, and the command numbers differ by model, so nothing is sent.
- I found no source we may use that documents how to read `0x8061`, the newer Logitech report-rate feature. Mice that only have that one go on to the guided test.
- To read Roccat's settings, the scan first tells the mouse which profile it wants. It names the profile already in use, so nothing changes.
- Unfamiliar mice are sent output reports with `WriteFile`. Microsoft warns that `HidD_SetOutputReport`, which the app uses for the CrazyLight, can make some devices unresponsive.
- A reply counts only if it passes that protocol's own checks (echoed command, checksum, length) and decodes to a real rate. Anything else is recorded as "unexpected reply", with its bytes.
- Each command gets at most three tries with a short timeout. A sleeping wireless mouse leads to "move your mouse and try again".

libratbag is MIT-licensed, and so is razerqdhid, the source for Razer's `0x8E`. Anything adapted from them is credited in a new `THIRD_PARTY_NOTICES.md` that ships with the app. No code is copied from OpenRazer or Solaar, which are GPL.

## Step 3: the guided test

Offered when no known command returned a rate. It watches three things on the picked device only:

1. **Replies.** It listens on the device's vendor-specific interfaces, which Windows lets several programs open at once. It never listens on keyboard or standard mouse interfaces.
2. **Readable settings.** It reads the feature reports the device declares on those interfaces, and nothing undeclared.
3. **Real polling rate.** It measures this from mouse movement, which works for any brand.

Sequence:

1. Record for a few seconds with nothing changing, to learn which bytes change by themselves. Those are ignored later.
2. Ask for 1000, 500, then 125 Hz. The user can pick "not available" and choose another rate their software offers.
3. Ask for the first rate again.

A byte is a **candidate** only if it was steady at rest, differed between rates, and returned to its first value when the first rate came back. The report lists candidates with their value at each rate, and notes when the values match a known encoding. Candidates are labelled as clues, never as answers.

At each step the measured rate is compared with the one requested. If they disagree, the report says so, because the user may have changed the wrong profile or the software may not have applied it.

Limits: 256 distinct replies per step with repeat counts, and 1 KB per report. The report says when a limit was reached.

## Optional switch test (Razer only)

Offered when a Razer read command returned a rate. Off by default, with a warning. It:

- saves the current rate, tries the rates that command can express, and checks each by reading it back;
- restores the original rate at the end, on error, on Cancel, when Settings closes and when the app quits normally;
- tells the user plainly, with the original rate, if restoring failed.

If the app is killed mid-test, the mouse keeps the last rate tried. The warning says so.

## Verdicts

| Verdict | Rule |
| --- | --- |
| **Ready to add** | A known command returned a valid rate, and any measured rate agrees with it |
| **Promising clues** | A known protocol answered without giving a usable rate, the read and measured rates disagree, or the guided test found at least one candidate |
| **Identified only** | None of the above |

Each report also says whether the app already has working code for that protocol. "Ready to add" on a Razer mouse may be one new device entry, so the report includes a suggested entry. On a Logitech mouse it means the protocol is known, but the app still needs Logitech support.

## The report

A short summary in plain English, followed by a block of JSON with a `schemaVersion`.

**Included:** app version, Windows build, the model name the user typed, and the results above.

**Left out:** serial numbers, Logitech unit IDs, device paths, usernames, computer name, other devices, and running programs.

Recorded replies are raw bytes, and a brand could put an identifier in them. The scan blanks any copy of the device's known serial number in those bytes, but it can't recognise every format. The review step says this.

## Filing the issue

- A new issue form, `.github/ISSUE_TEMPLATE/device-support.yml`, with fields for model, summary and full report (required), applies a new `device-support` label. The link can't set the label itself: GitHub returns a 404 when the user lacks permission to add labels.
- "Open GitHub issue" copies the full report, then opens the form with the title `Device support: <model> (VID:PID)`, the model and the summary filled in.
- If the full report also fits in the link, it is filled in too. Otherwise the app says "Paste the report into the last box (Ctrl+V)". The safe link length is found by testing.
- The user needs a GitHub account and clicks Submit. "Save to file" covers people without one.

The form and label must be on `main` before a release contains the button.

## How it fits the app

- **Scan logic** is a new `src/hardware/scan/` module, split into layout, known commands, guided comparison, rate measurement, and report. It uses the existing `HidPlatform` trait, so tests can use fake devices.
- **It runs on its own thread**, so the window stays responsive. Cancel works at every step.
- **Switching pauses during a scan.** The background worker gets "scan started" and "scan ended" messages. On start it finishes any check in progress, confirms, then stops all mouse traffic. On end it clears its caches and checks again. The end message is sent however the scan stops, including on an error.
- **Rate measurement** taps the existing raw mouse input, because Windows allows only one registration per program. It is off outside a scan and adds no work to normal use.
- **No new timers or background polling**, in line with the existing idle and battery rules.

## Check first

Two assumptions could change the design, so they are tested with throwaway code before anything else is built:

1. **Rate measurement.** I believe Windows 11 slows raw mouse input for background windows, and our listener is a hidden window. The docs I found don't settle it. If it is slowed, the Settings window has to receive the input during a scan. If it still can't be trusted above 1000 Hz, the report gives measurements only up to 1000 Hz.
2. **Listening alongside the brand's software.** Microsoft documents that several programs can open the same vendor interface. We need to see that a second listener really receives replies meant for the first.

Both can be tested on the Pulsar mouse here.

## Testing

- Fake-device tests for each known command: good reply, wrong checksum, wrong command, silence, unplugged mid-scan.
- A test that records every byte sent for each brand, and fails if anything outside the table above goes out.
- Candidate-finder tests using made-up recordings, including noisy bytes and a byte that never returns to its first value.
- Switch-test checks that the original rate is restored on each exit path.
- Report tests that plant a serial number, username and device path, and fail if any appear.
- Live run on the Pulsar mouse, confirming normal switching resumes afterwards.

Known commands for other brands can't be tested on real hardware here. They are marked "untested on hardware" in the report until a user confirms one.

## Delivery

Three pull requests, each useful by itself **(my call)**:

1. Scan, known commands, review and issue filing.
2. Guided test and rate measurement.
3. Razer switch test.

## Left to the builder

Exact wording and layout within the existing card style, timeouts, file names inside the module, and the JSON field names.

## Corrections made while planning

- Razer's second read command is `0x8E`, not `0x85`. razerqdhid documents it and uses it in code for the Basilisk V3.
- `0x8061` is noted but not read, following this document's rule about sources.
- ASUS keeps the rate in a different place depending on the model, so on an unlisted model the reply is a clue, not an answer.
- Output reports to unfamiliar mice go through `WriteFile`.
