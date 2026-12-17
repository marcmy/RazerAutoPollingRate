# Native Rust vs. Electron Benchmarks

This document records apples-to-apples performance, resource consumption, footprint, and switching-latency benchmarks comparing the native Rust Windows rewrite (`rewrite/native-rust`) against the prior Electron implementation (`main`).

## Test Environment

- **OS:** Microsoft Windows 11 Pro (`10.0.26300`, x64)
- **CPU:** AMD Ryzen 7 5800X (8-core / 16-thread)
- **RAM:** 31.9 GB
- **Connected Mouse Hardware:** Pulsar X2 CrazyLight wired (`VID_3710&PID_3524`, interface `MI_01&COL05`)
- **Electron Baseline:**
  - Runtime measurements: Scoop-installed Electron build (`20261211.0525`, `C:\Users\marcm\scoop\apps\razerautopollingrate\current\razerautopollingrate.exe`)
  - Installer/package size reference: latest published rolling GitHub release (`20261216.1723`, Squirrel `Setup.exe` and `-full.nupkg`)
- **Native Rust Build:**
  - Toolchain: `rustc 1.100.1` (`stable-x86_64-pc-windows-msvc`)
  - Release profile: `opt-level = "s"`, `lto = true`, `codegen-units = 1`, `strip = true`, `panic = "abort"`
  - Installer compiler: Inno Setup `7.1.1` (`lzma2/ultra64`, solid compression)

All runtime benchmarks executed both builds in isolated temporary user-data directories (`--user-data-dir` + `APPDATA` for Electron; `RAPR_USER_DATA_DIR` for Rust) with identical `cfg/config.ini` settings (`autostart = false`, `auto_detect_games = false`, `auto_check_updates = false`), measuring the entire process tree spawned by each app (including Chromium helper processes, `powershell.exe`, and `conhost.exe` children for Electron).

---

## Summary Comparison

| Metric | Electron (`main`) | Native Rust (`rewrite/native-rust`) | Improvement |
| --- | ---: | ---: | ---: |
| **Startup Time (median, 5 runs)** | 883.0 ms | **57.3 ms** | **15.4× faster** |
| **Idle OS Processes** | 9 (`3× app`, `3× powershell`, `3× conhost`) | **1** (`razerautopollingrate.exe`) | **9× fewer processes** |
| **Idle Private Working Set** | 149.98 MB | **1.86 MB** | **80.6× lower** |
| **Idle Total Working Set** | 515.43 MB | **12.79 MB** | **40.3× lower** |
| **Idle Committed Memory** | 347.50 MB | **2.59 MB** | **134.2× lower** |
| **Idle CPU (30s wired steady-state)** | 250.0 ms (0.833% of 1 core) | **93.8 ms (0.312% of 1 core)** | **2.7× lower** |
| **Windows Installer (`Setup.exe`)** | 157.48 MB (165,127,680 B) | **3.95 MB (4,143,888 B)** | **39.9× smaller** |
| **Update / Portable Archive** | 157.13 MB (164,759,845 B `.nupkg`) | **2.36 MB (2,472,966 B `.zip`)** | **66.6× smaller** |
| **Installed Disk Footprint** | 393.59 MB (1,503 files) | **4.61 MB (2 files)** | **85.4× smaller** |
| **Match → Hardware Check Latency** | 89.0 ms (89–119 ms) | **55.0 ms (53–55 ms)** | **1.6× faster HID I/O** |
| **Foreground Switch Trigger** | 1000 ms PowerShell poll + 1500 ms loop | **Event-driven `SetWinEventHook`** | **Immediate wake** |

---

## Detailed Benchmark Results

### 1. Startup Time (Cold/Warm Launch → First Ready Check)

Measured across 5 sequential isolated launches with `diagnostic_logging = true` and a configured rule (`charmap.exe 1000`) already running, timing from `Process::Start` until the initial session diagnostic log file is created on disk:

| Run | Electron | Native Rust |
| --- | ---: | ---: |
| Run 1 | 910.3 ms | 73.7 ms |
| Run 2 | 869.7 ms | 56.1 ms |
| Run 3 | 883.0 ms | 47.1 ms |
| Run 4 | 870.5 ms | 57.3 ms |
| Run 5 | 888.6 ms | 66.6 ms |
| **Median** | **883.0 ms** | **57.3 ms** |
| **Range (min–max)** | 869.7–910.3 ms | 47.1–73.7 ms |

### 2. Idle Memory Consumption & Process Tree Footprint

Measured after a 6-second warm-up followed by 30 seconds of steady-state idle in the system tray (`diagnostic_logging = false`, no matching rule active):

| Metric | Electron (Isolated) | Native Rust (Isolated) | Notes |
| --- | ---: | ---: | --- |
| Process Count | 9 | **1** | Electron spawns 3 Chromium processes + 3 persistent `powershell.exe` + 3 `conhost.exe` helpers |
| Private Working Set (`WorkingSetPrivate`) | 149.98 MB | **1.86 MB** | Measured across entire spawned process tree via `Win32_PerfFormattedData_PerfProc_Process` |
| Total Working Set (`WorkingSet64`) | 515.43 MB | **12.79 MB** | Rust loads zero Chromium, Node.js, WebView2, or GPU driver DLLs |
| Private Committed Bytes (`PrivateMemorySize64`) | 347.50 MB | **2.59 MB** | |

For additional context, the live long-running resident Electron tray session on this same machine (`3× razerautopollingrate.exe` + `3× powershell.exe`) occupied **519.9 MB** total Working Set across 6 processes prior to testing.

### 3. Idle CPU Usage (30-Second Steady-State Window)

Measured as total `TotalProcessorTime` delta across every process in the spawned tree over a 30-second steady-state idle window with the wired Pulsar X2 CrazyLight (`3710:3524`) attached:

| Build | 30s Total CPU Time | Avg. % of 1 Core | Behavior |
| --- | ---: | ---: | --- |
| Electron | 250.0 ms | 0.833% | Main 1500 ms loop + 1000 ms PowerShell foreground poller + PowerShell Raw Input & HID helpers |
| **Native Rust** | **93.8 ms** | **0.312%** | Native Win32 SetupAPI/HID wired recovery check at 1500 ms; zero PowerShell helpers |

> **Wireless CrazyLight sleep preservation:** Wired CrazyLight devices (`3710:3414`, `3710:3524`) intentionally keep routine recovery checks active to match prior hardware behavior. On a wireless Pulsar X2 CrazyLight (`3710:5406`), once the requested rate and Turbo state are verified and 10 seconds elapse without Raw Input mouse activity, the Rust runtime enters its sleep-preservation pause and drops background USB/HID queries to zero until real mouse input, a foreground/rule change, or a USB device event arrives.

### 4. Installer, Portable Package & Disk Footprint

| Artifact | Electron | Native Rust | Ratio |
| --- | ---: | ---: | ---: |
| Windows Installer (`Setup.exe`) | 165,127,680 B (157.48 MB) | **4,143,888 B (3.95 MB)** | **39.9× smaller** |
| Portable / Full Update Archive | 164,759,845 B (157.13 MB `.nupkg`) | **2,472,966 B (2.36 MB `.zip`)** | **66.6× smaller** |
| Installed Directory | 412,711,405 B (393.59 MB, 1,503 files) | **4,835,328 B + `version.json` (4.61 MB, 2 files)** | **85.4× smaller** |

### 5. Switching Latency & Hardware Dispatch

Because the desktop foreground was held by `GameInputServiceWindow` during unattended benchmark execution, switching latency was evaluated using two complementary measurements on live hardware:

1. **End-to-End Rule-Activation & HID Dispatch (5 runs each, `detection_mode = running`):** With `winver.exe` keeping the diagnostic session active at 500 Hz and `charmap.exe 1000` configured as a higher-priority rule, `charmap.exe` was launched 5 times and timestamps were measured from spawn to `detection_selection` and completed `polling_check` on the live `3710:3524` mouse:

| Metric | Electron (5 runs) | Native Rust (5 runs) |
| --- | ---: | ---: |
| Spawn → Match (`detection_selection`, median) | 511.6 ms (477.3–1181.4 ms) | **430.8 ms** (412.8–451.9 ms) |
| Spawn → HID Check Complete (`polling_check`, median) | 604.2 ms (566.3–1300.4 ms) | **485.8 ms** (467.8–506.9 ms) |
| **Match → HID Check Delta (`polling_check - detect`, median)** | **89.0 ms** (89.0–119.0 ms) | **55.0 ms** (54.0–55.0 ms) |

2. **Foreground-Window Mode Architecture & Native HID Round-Trip:**
   - **Electron** polls the foreground window every **1000 ms** via a persistent PowerShell script (`foregroundProcess.js`) and evaluates rules on a **1500 ms** `setInterval`, introducing 0–2500 ms of polling jitter before HID I/O begins.
   - **Native Rust** subscribes to Win32 `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` directly on its native UI thread and immediately signals the backend worker via `Condvar`, resolving the focused process via `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `QueryFullProcessImageNameW` in sub-millisecond time.
   - In a live foreground transition captured during validation (`12-16-2026-charmap.exe.txt`), Rust completed `detection_selection` → `polling_check` on the attached wired CrazyLight in **53.0 ms**.
   - Standalone cold CLI probe round-trip (`razerautopollingrate.exe --probe-pulsar`, 5 runs, including process launch + SetupAPI enumeration + HID open + profile/rate/battery read): **81.2 ms median** (`75.2–126.1 ms`).

---

## Live Read-Only Hardware Verification

Verified directly against the connected wired Pulsar X2 CrazyLight (`VID_3710&PID_3524`) with zero protocol writes and zero PowerShell helpers:

```text
> razerautopollingrate.exe --smoke-usb
USB/HID smoke OK: 10 total devices (0 Razer, 1 CrazyLight, 0 unknown Pulsar)
  CrazyLight: 3710:3524

> razerautopollingrate.exe --probe-pulsar
CrazyLight read-only probe succeeded (3710:3524): profile 1, 125 Hz
Probe result: PID=0x3524, profile=1, rate=125 Hz, battery=Some(100)%, charging=Some(true), voltage=Some(4138) mV
```
