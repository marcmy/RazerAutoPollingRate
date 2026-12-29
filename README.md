# Razer Auto Polling Rate

A lightweight, native Rust Windows tray app for automatically switching polling rates on supported Razer, Pulsar and Logitech gaming mice based on the app or game you are using — with zero Electron, Node.js, WebView2, or runtime PowerShell helpers.

This maintained fork provides event-driven foreground-window switching (`SetWinEventHook`), native Win32 Raw Input & HID/USB device support, full executable path rules, a native Settings GUI, validated Pulsar X2 CrazyLight support, per-game CrazyLight Turbo Mode automation, safer config parsing, comprehensive Rust regression tests, CI, and Windows Inno Setup / portable / Scoop packaging. See [docs/benchmarks.md](docs/benchmarks.md) for measured startup, memory, CPU, installer size, and switching-latency comparisons against the previous Electron implementation.

Original project credit is preserved for Philip B and the upstream fork by Neil C / nchaudhury.

## Download

Get the latest Windows build from the [Releases page](https://github.com/marcmy/RazerAutoPollingRate/releases).

The Windows build is unsigned, so SmartScreen may warn on first run.

## What It Does

On supported Razer hardware, this app provides tray-based polling-rate control without relying on Synapse profiles. On the validated Pulsar X2 CrazyLight path, it can switch polling rates directly and optionally enable Turbo Mode per game, returning Turbo Mode to off when no matching game is active.

Default behavior for new installs:

- **Detection mode:** Foreground window
- **Inactive polling rate:** 500 Hz
- **Default game polling rate:** 1000 Hz for newly picked apps
- **Detection enabled:** enabled each time the app starts
- **Settings and rule editing:** tray menu GUI, no manual text editing required

Razer Synapse does **not** need to be running. Synapse may show stale polling-rate information while this app controls the dongle.

The app does not include telemetry or analytics. Automatic update checks contact GitHub once per day by default and can be disabled in Settings. Downloads start only after you choose to install an update; the app verifies the installer digest, runs the installer, relaunches itself, and shows the new release notes after the update completes.

## Supported Hardware

The automatic backend currently supports:

- **Razer:** HyperPolling devices handled by the included USB report logic. Razer remains the preferred backend when both supported vendors are connected.
- **Pulsar X2 CrazyLight (VID `3710`, PID `5406`):** hardware-validated polling-rate control on interface 1 / Col05 using the 17-byte Nordic HID protocol. Turbo Mode is exposed only after the app successfully reads the setting from the detected CrazyLight, so firmware without that capability does not show the per-game Turbo option.
- **CrazyLight over USB cable (VID `3710`, PID `3414` or `3524`):** shows the wired connection, estimated battery percentage and charging state. Cable support is currently read-only; automatic polling-rate and Turbo changes resume through the wireless dongle after unplugging the cable. The original `3414` model is limited to 1000 Hz; newer firmware's wired limits can differ.
- **Logitech PRO X3 SUPERSTRIKE (receiver VID `046D`, PID `C54F`):** experimental polling-rate control up to the highest rate the mouse offers, through the wireless receiver only. The app asks the mouse for its name and leaves any other Logitech mouse on that receiver alone. The mouse refuses rate changes while it uses its onboard memory profile, which it does whenever G HUB is closed. Either keep G HUB running with On-Board Memory Mode off, or turn on **Switch off the onboard profile when needed** in Settings. The app then switches the profile off while another rate is needed, and back on when the profile's own rate is wanted again, when you disable detection or when the app exits. It keeps the DPI, but button and click settings from the profile may not apply in the meantime. Battery level is not shown.

Unknown Pulsar product IDs are diagnostics-only and receive no protocol traffic, unless you choose to scan that mouse (see below).

### My mouse isn't supported

Open **Settings > Diagnostics** and choose **Scan my mouse**. It works with any brand and doesn't change any setting on the mouse:

1. Move the mouse you want to scan, type its brand and model, and choose **Scan**. Automatic switching pauses until the scan ends.
2. Check the report. It lists the mouse's IDs and interfaces, the settings reports it offers and, for Razer, Pulsar and Logitech, the answers to a few known read commands. Serial numbers, device paths and your user and computer names are removed where the app recognizes them.
3. Choose **Open GitHub issue**. The app opens a filled-in form in your browser. If the report is too long for that, it is copied instead and you paste it into the last box. Nothing is sent until you submit it there, which needs a GitHub account.

## Tray Menu

Right-click or click the tray icon to access:

- **Settings** — open all persistent settings and polling rules
- **Enabled / Disabled** — temporarily enable or disable detection; this resets to enabled on every app start
- **Pick Window (F3 in game)** — focus an app/game and press F3 to add it with the default game polling rate
- **Exit** — exit the tray app

The tray tooltip shows the current rate, target rate, detection mode, and matched rule/process.

For a supported CrazyLight, the tray icon shows a larger rate above a green battery graphic (red at 20% or lower when discharging). Hover over the tray icon or the detected mouse in Settings to see the percentage. The estimate uses Pulsar's voltage calibration and gradual changes, with history saved per mouse across cable changes and restarts. Battery is normally read once a minute using the existing HID helper. Starting while charging without a recent baseline shows a striped battery with Charging until a percentage can be established; unavailable readings leave the regular rate icon in place. Battery reporting is currently supported for the CrazyLight only.

On Windows, the validated wireless CrazyLight (`3710:5406`) stops configuration and battery queries after ten seconds without real mouse input, once the requested rate and Turbo state have been verified. This gives its firmware an uninterrupted opportunity to enter sleep using its existing Auto Sleep setting. The tray shows the last verified rate, and battery hover details say **cached while idle**. RAPR does not change the mouse's sleep timer or claim to measure its actual sleep state.

While the mouse is in use, verified CrazyLight settings are not re-read every check: unlike Razer mice, where Synapse can change the rate behind RAPR's back, nothing else rewrites them. Rate and Turbo are read again only when the target rate, Turbo setting, matched game, or receiver connection changes, after a failed check, and on the first check after idle. The only routine traffic while the mouse moves is the once-a-minute battery read.

Real movement, buttons or scrolling resume checks immediately. Changes to the requested game/desktop rate or Turbo setting, receiver reconnects and cable changes also trigger fresh verification; battery data is refreshed after resuming. If passive input monitoring is unavailable or settings verification fails, normal checking continues. Razer, wired CrazyLight and unknown Pulsar device handling retain their existing behavior.

The Logitech mouse is left alone after ten idle seconds in the same way. While it is in use its rate is checked regularly, because G HUB can change it.

## Settings

Use **Settings** from the tray menu to manage:

- Inactive polling rate
- Default game polling rate
- Detection mode
- Autostart
- Diagnostic logging and verbose diagnostic logging
- Polling rules
- Opening `config.ini` in Notepad

The config file remains the backend storage, but normal use does not require opening it manually:

```text
%APPDATA%\RazerAutoPollingRate\cfg\config.ini
```

Older `processlist.cfg` rules are migrated into `config.ini` the first time a new config is created.

Settings writes flush a unique temporary file before atomically replacing the original. Successful saves keep a validated previous copy in `config.ini.bak` and `config.json.bak` (startup also seeds missing backups from valid existing files). If a primary is missing or obviously corrupt, the application will use a valid backup and log the recovery. If neither copy is readable, startup reports the error rather than silently resetting polling settings; keep the damaged files for manual recovery.

Diagnostic logging is off by default. When enabled, the app uses running-process detection to start a dated per-program log only while one of your configured executables is running, even if foreground-window detection is the active switching mode. Logs are kept in:

```text
%APPDATA%\RazerAutoPollingRate\diagnostic-logs
```

The app keeps up to 10 diagnostic log files. Verbose diagnostic logging adds lower-level polling-loop and process-scan events.

## Polling Rules

Rules can match either a bare executable name or a quoted full executable path.

Bare process-name rule:

```text
process.exe pollingRate
```

Full-path rule:

```text
"C:\Program Files (x86)\Steam\steamapps\common\Apex Legends\r5apex_dx12.exe" pollingRate
```

Elevated or protected games may hide their full executable path from Windows' usual process query. RAPR also tries Windows' limited-access image-path lookup to identify the exact installation, even when Task Manager cannot show its command line. If both lookups fail, a bare `.exe` rule can match the game by name:

```text
r5apex_dx12.exe 4000
```

When the path remains unavailable, copies with the same executable name can share a polling-rate match if their effective rate and detection mode agree. Different Turbo settings do not block that shared rate: Turbo stays off until the installation can be identified. If both copies should use Turbo even without a path, give them the same Turbo setting.

Valid polling rates:

```text
125 250 500 1000 2000 4000 8000
```

Example config:

```text
# Apex Legends
r5apex.exe 1000
r5apex_dx12.exe 4000
"C:\Program Files (x86)\Steam\steamapps\common\Apex Legends\r5apex_dx12.exe" 4000

# Counter-Strike
cs2.exe 4000

# Arc Raiders
"C:\Program Files (x86)\Steam\steamapps\common\Arc Raiders\PioneerGame.exe" 1000
```

Matching rules:

- Exact executable path matches beat name fallbacks and bare process-name matches.
- When rules have the same specificity, config order wins.
- Windows path matching is case-insensitive.
- Paths with spaces must be quoted.
- Bare `.exe` rules are the recommended fallback for elevated/protected games when Windows hides the full path.
- Invalid entries are ignored and logged instead of crashing the app.

## Detection Modes

### Foreground Window

This is the default for new installs. The app checks the currently focused window, resolves the owning process, and matches that process against your rules.

When the focused app does not match any rule, the app switches to the inactive polling rate.

This behaves closer to Synapse app-profile switching and avoids keeping the mouse at a high polling rate just because a game is still running in the background.

Game cards show **Focused** for the selected game and **Not active** for other games. With duplicate installations whose path cannot be identified, cards show **Copy unknown** for the shared rate instead of highlighting both copies as active.

### Running Processes

This keeps the older behavior. If any configured process is running, it can match even if it is minimized or unfocused.

Use this only when you specifically want background-running processes to hold their configured polling rate.

## Pick Window

Choose **Pick Window (F3 in game)** from the tray menu, focus the app or game you want to add, then press F3. The app adds the focused process to `config.ini` using the default game polling rate and applies it on the next check immediately.

If Windows exposes the full executable path, the picked rule uses the full path. If Windows hides the path, such as for some elevated or protected games, the picked rule falls back to the bare `.exe` name.

## Notes And Limitations

- Foreground-window detection uses the focused process name and, when available, its executable path. Some protected apps may still deny both path lookups; conflicting rate or detection rules then require an identifiable path or a bare process-name rule.
- The tray Enabled/Disabled toggle is runtime-only and always starts enabled.
- Razer Synapse may display stale polling-rate values while this app controls the dongle.
- If Synapse also tries to change polling rate, the two apps may fight over the setting.
- If 8000 Hz is requested on unsupported hardware, the app falls back to 4000 Hz and logs/shows a warning.
- Foreground-window switching reacts immediately via Win32 `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)`, while Razer Synapse-drift verification and running-process mode retain lightweight background recovery checks (default 1500 ms).

## Troubleshooting

### Supported mouse not found

Make sure a supported Razer device, the validated Pulsar X2 CrazyLight or the Logitech PRO X3 SUPERSTRIKE is connected and not blocked by another process. The tray tooltip should show an error instead of crashing the app.

### Synapse shows the wrong rate

This can be stale Synapse UI state. Use the app tray tooltip or an external polling-rate tester to confirm the real active rate.

### Synapse fights with the app

Close Razer Synapse or stop changing polling rate in Synapse while this app is running.

### App stuck or error tray icon

Check the tray tooltip and the app log:

```text
%APPDATA%\RazerAutoPollingRate\error.log
```

Invalid config entries, device access failures, and USB/HID cleanup warnings are logged there.

### Mouse stutters or unexpected polling-rate changes

Enable Diagnostic logging in Settings, reproduce the issue, then check the matching dated log in:

```text
%APPDATA%\RazerAutoPollingRate\diagnostic-logs
```

Enable Verbose diagnostic logging for additional process-scan and polling-loop events.

### Autostart is disabled in Windows Startup Apps

Toggle Autostart off and back on in Settings. The app updates both the startup shortcut and Windows' Startup Apps approved state.

## Development

Requires a stable Rust toolchain (`x86_64-pc-windows-msvc`) and, for building the Windows installer locally, [Inno Setup](https://jrsoftware.org/isinfo.php) (`iscc`).

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo build --release --locked
```

To package a local portable ZIP and Inno Setup installer:

```powershell
.\target\release\release_tools.exe package-portable .\target\release\razerautopollingrate.exe 1.3.6 .\out\make\RazerAutoPollingRate-1.3.6-win64-portable.zip .\out\staging\version.json
.\target\release\release_tools.exe validate-update-package .\out\make\RazerAutoPollingRate-1.3.6-win64-portable.zip 1.3.6 --version-field version
iscc /DDisplayVersion=1.3.6 /DInternalVersion=1.3.6.0 .\installer\RazerAutoPollingRate.iss
```

Read-only CLI diagnostics built into `razerautopollingrate.exe`:

- `--print-version` — print the build's display version (`YYYYMMDD.HHMM` for rolling builds or SemVer)
- `--smoke-usb` — enumerate connected USB/HID mice without sending protocol writes
- `--probe-pulsar` — read-only discovery and status probe for a connected Pulsar X2 CrazyLight

The project includes Rust regression test coverage for config parsing and migration, process/path matching, foreground-process lookup behavior, game library discovery, Razer and CrazyLight HID/USB protocol handling, battery calibration and smoothing, wireless idle sleep preservation, Turbo Mode automation, native Raw Input filtering, tray icon rendering, Settings save-race safety, updater staging/rollback, and release packaging.

CI runs formatting, Clippy, RustSec dependency audits, and the full automated test suite on pushes and pull requests. Application-affecting commits merged to `main` are stamped with a `YYYYMMDD.HHMM` CalVer, built into Windows Inno Setup installers and portable ZIPs, published as the latest rolling GitHub release, and mirrored to the Scoop bucket. Workflow, docs, tests, and repository-metadata-only changes do not create rolling releases.

## Manual Hardware Test Checklist

Automated tests mock parsing, matching, rate selection, protocol, updater, and compatibility logic. Real hardware behavior still needs manual verification:

- Start the app with the supported mouse disconnected and confirm it stays running with a useful tray error.
- Connect a supported Razer device or the validated CrazyLight and confirm the tray/settings UI shows the detected mouse plus current and target polling rate.
- Add a foreground-window rule for a game in Settings and confirm focusing the game switches to the configured rate.
- Use Pick Window, focus a game, press F3, and confirm a rule is added at the default game polling rate.
- Alt-tab away and confirm the app returns to the inactive polling rate.
- Add both a bare process rule and a full-path rule and confirm the full-path rule wins.
- Save rules in Settings and confirm the settings window stays usable without exiting the tray app.
- Add an invalid config line and confirm it is ignored and logged.
- Request 8000 Hz on unsupported hardware, if available, and confirm it falls back safely.
- On Razer hardware, run with Synapse open and confirm any conflict is understandable from tray/log status. On CrazyLight, verify Turbo Mode appears only when the device read succeeds and resets to off after leaving the matching game.

## License

ISC. See `Cargo.toml` for project metadata.


### Scoop installations

Scoop manages updates for its own installations. Exit the tray app before running scoop update razerautopollingrate. The native app will not replace Scoop-managed files through its self-updater. Autostart uses the stable current junction when available, and your existing AppData configuration is retained.
