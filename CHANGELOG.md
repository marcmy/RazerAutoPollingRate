# Changelog

## Unreleased

### Added

- Added experimental polling-rate switching for the Logitech PRO X3 SUPERSTRIKE through its wireless receiver, with an opt-in setting that switches off its onboard profile when that blocks a rate change.
- **Scan my mouse** now reads the current rate, the supported rates and the onboard-profile setting of newer Logitech mice.
- Added **Scan my mouse** in Settings > Diagnostics, for mice the app doesn't support yet. It describes a mouse of any brand without changing its settings, shows the full report for review, and opens a filled-in GitHub issue.
- Added CrazyLight battery percentage below the polling rate in the tray icon, plus battery and charging status in the tooltip and Settings. Battery reads are refreshed once a minute and unavailable readings do not interrupt automatic rate switching.
- Added read-only wired CrazyLight detection for USB IDs `3710:3414` and `3710:3524`, so plugging in the charging cable no longer appears disconnected. The wired connection shows its reported rate; wireless polling-rate and Turbo automation resume after unplugging the cable.

### Changed

- Rewrote the Windows application as a standalone native Rust binary (`razerautopollingrate.exe`), eliminating Electron, Node.js, WebView2, and all runtime PowerShell helper processes while preserving full `%APPDATA%\RazerAutoPollingRate` configuration, Razer/Pulsar hardware protocol, Turbo Mode, battery calibration, and wireless sleep-preservation parity.
- Replaced foreground-window and HID/Raw Input polling helpers with event-driven Win32 APIs (`SetWinEventHook`, `RegisterRawInputDevices`, `WM_DEVICECHANGE`, `RegisterHotKey`, native SetupAPI/HID/WinUSB I/O, and native Win32 tray + CPU-rendered `egui` UI with zero GPU driver overhead).
- Migrated packaging, in-app self-updates, CI, Dependabot, and supply-chain security scanning to Rust (`Inno Setup` installer, portable `.zip` with pure-Rust staging and rollback, Scoop-compatible artifact layout, and `cargo-audit` / RustSec).
- Replaced the CrazyLight tray percentage text with a green battery graphic and enlarged the polling-rate digits. Percentages are shown on hover; a low battery turns red.
- The post-update What's New window now shows the latest five release versions and provides a link to the full changelog.

### Fixed

- Fixed the Settings window and update windows using up to a full CPU core while open. They now use next to none while untouched and far less while the mouse moves over them.
- Fixed settings edits being lost when an earlier asynchronous save completes. Pending changes are preserved and library rescans wait for the latest save to finish successfully.

- Fixed fixed-directory automatic update staging by extracting the verified update package directly with Windows native tar, validating the extracted version and executable, and retaining extraction diagnostics on failure.

- Reduced wireless CrazyLight radio traffic while the mouse is in use. Once the requested rate and Turbo state are verified, RAPR no longer re-reads them every 1.5 seconds (previously five requests per check with Turbo rules); they are re-verified only when the target, matched game or receiver connection changes, after an error, or when input resumes after idle. Battery is still read once a minute. Each full check now reads Turbo once instead of twice. Razer behavior is unchanged.
- Fixed `error.log` growing continuously (hundreds of MB) with a CrazyLight connected, regardless of the diagnostic logging setting. The HID collection is now logged only when a different one is selected, overlapping-check notices go only to diagnostic logs, and repeated 8000 Hz fallback warnings are logged once. `error.log` also now rotates to `error.log.old` at 1 MB.
- Fixed repeated wireless CrazyLight configuration reads interfering with entry into idle. After ten seconds without real mouse input and successful rate/Turbo verification, RAPR pauses configuration and battery queries and closes the HID helper. Input, requested settings changes and receiver reconnects resume checks; idle battery readings are labelled as cached. Razer and wired-device behavior is unchanged.
- Fixed protected games such as Apex Legends being unable to distinguish Steam and EA installations when Windows hides the usual process path. A limited-access Windows lookup now resolves the exact installation, applies its polling rate and Turbo setting, and highlights only its game card. Cards now distinguish focused games from inactive or unidentified copies.
- Fixed differing Turbo settings on same-name game copies blocking their shared polling rate. If both path lookups fail, the agreed polling rate still applies and conflicting Turbo stays off with an explanation in the tray and Settings hover details.
- Fixed CrazyLight battery estimates jumping when the charging cable is connected. Estimates now use Pulsar's voltage calibration and gradual changes, with battery history saved for the same mouse across wired/wireless connections and app restarts instead of directly displaying the coarse firmware percentage.
- Updated Electron Forge packaging tools to remove vulnerable transitive dependencies that blocked the Windows build audit.
- Fixed customized copies of the same game (such as Steam and EA Apex Legends) falling back to the desktop rate when Windows hides the executable path. Matching now accepts same-name rules whose effective polling rate, Turbo setting, and detection mode agree; conflicting rules still require an exact path.
- Rolling CalVer releases now publish real changelog entries added since the previous build, with meaningful commit subjects only as a fallback when no changelog entry was added.

## 20260916.0259

### Added

- Added hardware-validated Pulsar X2 CrazyLight polling-rate control for VID/PID `3710:5406` on interface 1 / Col05 using its 17-byte Nordic HID protocol, while keeping Razer preferred when both supported vendors are connected.
- Added per-game CrazyLight Turbo Mode automation with firmware/capability detection, plus automatic Turbo disable when no matching game is active.
- Added detected-mouse and CrazyLight Turbo state to the Settings runtime status.
- Added CalVer rolling builds and in-app update checks with a once-daily default, a Settings toggle, deferred notifications while a game is active, app-owned download/install progress, automatic relaunch, and a post-update changelog.

### Changed

- Cached CrazyLight HID path/capability discovery and reused a persistent PowerShell/native HID output-report helper instead of starting a helper process for every command.
- Kept unknown Pulsar product IDs diagnostics-only until their protocol identity is explicitly validated.

### Fixed

- Fixed in-app updates for fixed, portable, and package-manager installs so the current installation directory is replaced in place and the same executable path is relaunched.
- Fixed updater handoff reliability by waiting for an explicit updater-ready marker and launching the detached Windows updater through a `cmd /c start /b` trampoline.
- Fixed update prompts/check state so manual checks surface the available update reliably and do not leave the tray stuck on "Checking for Updates...".

## v1.3.6

### Added

- Added Heroic Games Launcher discovery from current and legacy Legendary installed-game metadata, including games installed in custom locations on non-system drives.
- Added regression coverage confirming known game libraries are discovered on non-system drives.

## v1.3.5

### What's Changed
* Harden Electron navigation and routine CI by @marcmy in https://github.com/marcmy/RazerAutoPollingRate/pull/60
* Bump anchore/sbom-action from 0.24.0 to 0.24.2 by @dependabot[bot] in https://github.com/marcmy/RazerAutoPollingRate/pull/61
* Bump github/codeql-action/upload-sarif from 4.37.8 to 4.37.9 by @dependabot[bot] in https://github.com/marcmy/RazerAutoPollingRate/pull/62
* build(deps): bump the npm_and_yarn group across 1 directory with 2 updates by @dependabot[bot] in https://github.com/marcmy/RazerAutoPollingRate/pull/63
* feat: single instance and Synapse tray colors by @marcmy in https://github.com/marcmy/RazerAutoPollingRate/pull/64

## v1.3.4

### Fixed

- Improved automatic executable selection so crash/reporting helpers such as `crashmsg.exe` are ignored in favor of real game binaries.
- Treat launcher executables as fallback-only candidates so short-lived launchers do not beat persistent game processes such as `r5apex_dx12.exe`.
- Prefer rerelease/remastered/enhanced binaries over legacy root executables when both are present in one game install.
- Explicit executables inside an auto-detected game folder now merge into that game card and retain the parent game name instead of a build subfolder such as `rerelease`.
- Filter standalone provider launcher/client entries from automatic game discovery while keeping custom folders permissive for community clients and alternate engines.
- Added a Windows embedded-icon fallback when Electron returns the generic executable icon for a game binary.
- Updated Electron and replaced the vulnerable transitive `extract-zip` build dependency with Electron's maintained internal package without moving to a Forge prerelease.

### Added

- Added automatic game-library discovery for Steam libraries plus common Xbox, Epic, EA, GOG, Ubisoft, Riot, Rockstar, Amazon Games, itch.io, and HoYoPlay locations, with custom game folders and rescanning.
- Added automatic foreground game matching under detected library roots without generating permanent polling rules.
- Added per-game polling-rate and detection-mode overrides, including inherited defaults and running-process fallback for elevated games.
- Added editable per-game display names so manually added games and unusual folder layouts can use a friendly name without changing detection.
- Added Hide / ignore game support plus a Hidden filter for restoring ignored entries; ignored games do not activate automatic or explicit polling rules.
- Added executable icons, searchable game cards, source badges, customized indicators, and live running/polling status.

### Changed

- Rebuilt Settings into General, Games, Game Libraries, and Diagnostics views with a card grid and per-game configuration dialog.
- Made game cards denser so more titles fit in the Games view at once.
- Existing polling rules remain compatible and now appear as game overrides instead of a large editable table.
- Store custom display names and ignored-game state separately from polling rules so cosmetic/ignore changes do not create fake rate overrides.
- Moved diagnostic and advanced controls into a dedicated Diagnostics page.
- Hardened CI/release packaging by prefetching and SHA256-verifying the exact Electron Windows ZIP before handing it to Electron Packager.

## v1.3.3

### Added

- Added support for the Razer DeathAdder V4 Pro wired (`VID_1532&PID_00BE`) and wireless (`VID_1532&PID_00BF`) at up to 8000 Hz.

## v1.3.2

### Added

- Added support for the Razer Viper V3 Pro wireless (`VID_1532&PID_00C1`).
- Added support for the Razer Viper V4 Pro wired (`VID_1532&PID_00E5`) and wireless (`VID_1532&PID_00E6`).
- Added per-device USB interface selection so Viper V4 Pro polling-rate commands use interface index `0x03` while existing devices continue using `0x00`.
- Added the debug-only `polling_check_interval_ms` config value, defaulting to `1500` ms with an accepted range of `200`–`60000` ms.
- Added per-probe verbose diagnostics for comparing polling-check intervals and investigating transient dongle responses.

### Fixed

- Restored continuous dongle verification while detection is enabled so polling-rate changes from Razer Synapse are corrected promptly.
- Removed the v1.3.0 target-change gating, five-minute health checks, and exponential USB backoff that delayed recovery and weakened continuous enforcement.
- Added three immediate polling-rate query attempts within the same open USB session before reporting a check failure.
- Kept USB access fully disabled while the runtime detection toggle is off.
- Suppressed repeated identical error notifications while normal recovery checks continue.

### Contributors

- Thanks to [@jacky50403](https://github.com/jacky50403) for the hardware-tested Viper V3 Pro and Viper V4 Pro support in [PR #21](https://github.com/marcmy/RazerAutoPollingRate/pull/21).

## v1.3.1

> Superseded almost immediately by v1.3.2. These hardware-support changes are also included in the v1.3.2 notes.

- Added support for the Razer Viper V3 Pro wireless (`VID_1532&PID_00C1`).
- Added support for the Razer Viper V4 Pro wired (`VID_1532&PID_00E5`) and wireless (`VID_1532&PID_00E6`).
- Added per-device USB interface selection so Viper V4 Pro polling-rate commands use interface index `0x03` while existing devices continue using `0x00`.
- Thanks to [@jacky50403](https://github.com/jacky50403) for the hardware-tested contribution in PR #21.

## v1.3.0

- Decoupled the 1500 ms process-detection loop from physical dongle access so responsive app switching no longer requires opening and querying the dongle every cycle.
- Reused one WebUSB context and limited dongle access to startup, polling-target changes, retries after failures, and a five-minute health check.
- Changed the runtime Disabled mode to perform no dongle USB access until detection is enabled again.
- Added exponential retry backoff after USB access or polling-rate application failures.
- Added verbose diagnostic events explaining why each dongle access was performed or skipped.
- Added automated coverage for target-change gating, disabled-mode behavior, health checks, and retry backoff.

## v1.2.13

- Added optional diagnostic logging, controlled from Settings and disabled by default.
- Added an indented verbose diagnostic logging checkbox for lower-level process-scan and polling-loop events.
- Diagnostic logs start only while a configured executable is running, using running-process detection even when foreground-window mode is active.
- Logs capture detection selections, polling status, polling-rate change requests/results, and errors with timestamps.
- Diagnostic log files are named `MM-DD-YYYY-Program.txt`, stored under `%APPDATA%\RazerAutoPollingRate\diagnostic-logs`, and pruned to the latest 10 files.
- Changed Autostart to a checkbox and shortened the Settings dropdown widths for polling rates and detection mode.

## v1.2.12

- Added a short foreground-process miss grace period so transient empty foreground lookups do not immediately drop the mouse to the inactive polling rate while in-game.
- Kept the last known foreground process only briefly during lookup misses, then clears it after a sustained miss or replaces it immediately when a new foreground process is detected.

## v1.2.11

- Reduced foreground-mode idle CPU work by polling the foreground watcher every 1000 ms instead of 500 ms.
- Cached foreground process details by PID so WMI/tasklist process detail lookups only run when the focused process changes.

## v1.2.10

- Changed foreground-window detection to use one cached hidden watcher while foreground mode is active instead of launching a new PowerShell lookup every polling interval.
- Stopped the foreground watcher when detection is disabled, running-process mode is selected, or the app exits.
- Kept Pick Window on a one-shot foreground lookup so pressing F3 still captures the current focused process immediately.

## v1.2.9

- Replaced the growing tray menu with a compact menu for Settings, Enabled/Disabled, Pick Window, and Exit.
- Added a combined Settings window for inactive polling rate, default game polling rate, detection mode, autostart, polling rules, and opening `config.ini` in Notepad.
- Moved settings and polling rules into a single `config.ini` file, with migration from the old `processlist.cfg` rule file.
- Added a runtime detection toggle that is always enabled on app startup.
- Added Pick Window mode: choose it from the tray, focus an app/game, press F3, and the focused process is added with the default game polling rate.
- Added a default game polling rate setting, defaulting to 1000 Hz.
- Improved autostart enablement by also updating the Windows Startup Apps approved state.

## v1.2.8

- Improved foreground-window detection for elevated or protected apps so bare process-name rules can still match when Windows does not expose the executable path from unelevated apps.
- Documented that elevated/protected games may need bare `.exe` rules because Windows can hide the full executable path from unelevated apps.
- Simplified GitHub Actions: CI now verifies tests only, while the manual draft release workflow is the single path that builds Windows release assets, SHA256 hashes, and tags/releases.
- Updated the draft release workflow default tag to `v1.2.8-maintained`.

## v1.2.7

- Added foreground-window detection mode as the default for new installs while keeping running-process detection available from the tray menu.
- Added full executable path rules, including quoted paths with spaces.
- Added deterministic matching priority: full path rules beat bare process-name rules, and equal specificity keeps config order priority.
- Added a tray-launched GUI rule editor for adding, editing, deleting, browsing, reordering, and safely saving polling rules.
- Added tests for full-path parsing, case-insensitive path matching, specificity priority, and foreground-window selection.
- Known limitation: foreground-window detection is Windows process based and depends on Windows exposing the focused process path.

## v1.2.6-maintained

- Hardened `processlist.cfg` parsing while preserving per-process polling rates from the nchaudhury fork.
- Added support for CRLF/LF line endings, blank lines, comments, and extra whitespace.
- Added validation for polling rates: `125`, `250`, `500`, `1000`, `2000`, `4000`, and `8000`.
- Added deterministic config-order priority when multiple configured processes are running.
- Added automated `node:test` coverage for config parsing, process matching, rate selection, 8 kHz compatibility gating, and polling-check locking.
- Added GitHub Actions CI and a manual draft-release workflow for Windows x64 artifacts and SHA256 hashes.
- Updated the packaged Electron runtime and `node-abi` support while preserving native `usb` rebuild compatibility.
- Improved USB error handling and cleanup so missing, busy, unplugged, or unavailable dongles should not crash the tray app.
- Improved tray status text to show current rate, target rate, matched process, or error state.
- Real hardware smoke tested on a Razer HyperPolling Wireless Dongle (`VID_1532&PID_00B3`): read 1000 Hz, wrote the same 1000 Hz rate back, read back 1000 Hz, then released the interface and closed the USB handle.
- Known limitation: detection is based on running processes, not the foreground window.
- Known limitation: hardware smoke was a conservative USB smoke test, not extended gameplay or focused-window validation.
