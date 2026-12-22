# Mouse support scan: design

Date: 2026-12-18, simplified 2026-12-19 and approved the same day. The first version also decoded ASUS, SinoWealth and Roccat settings, sorted reports into verdicts, and planned a guided test and a Razer switching test. Those were dropped: too brand-specific, and the maintainer can do that analysis from a good report.

## Intent

Someone with an unsupported mouse of **any brand** can scan it inside the app and file a GitHub issue that says what the mouse is and what it offers. The maintainer works out support from there.

## What the scan does

1. **Identifies the mouse:** the model the user types, brand and product names, vendor and product ID, firmware version, connection.
2. **Lists its interfaces:** usage, report sizes and report IDs of each.
3. **Reads the settings reports it declares** on vendor-specific interfaces, once each, with the standard HID request (`HidD_GetFeature`). Raw replies are kept, undecoded.
4. **Tries the known read commands** for Razer, Pulsar and Logitech only. No other brand is sent a command.

There is no polling-rate command that every brand answers, so for some mice the report only says what they are.

## Rules

- No setting on the mouse is changed. Every command is checked against a fixed list in `wire.rs` before anything is opened.
- Only the mouse the user picked is touched. Keyboard and standard mouse interfaces are never listened on.
- Nothing runs until the user starts it: no new timers, polling or traffic. Normal switching pauses during a scan and does a full check afterwards.
- Issues are public, so reports leave out serial numbers, Logitech unit IDs, device paths, user and computer names, other devices and running programs. Raw replies could still hold an ID the app can't recognize, and the review step says so.
- Two identical mice: the user is asked to unplug one.

## Filing the issue

`.github/ISSUE_TEMPLATE/device-support.yml` has the fields `model`, `summary` and `report`, and sets the `device-support` label. The app opens the form with everything filled in and the title `Device support: <model> (VID:PID)`. A report too long for the link (5,500 characters) is copied instead, and the user pastes it.

The form and the label must exist on GitHub before a release contains the button.
