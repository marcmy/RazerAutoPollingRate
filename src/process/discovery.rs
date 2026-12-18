use crate::config::rules::{normalize_process_name, win32_basename};
use crate::process::matching::ProcessInfo;

pub const FOREGROUND_MISS_GRACE_MS: u64 = 5000;

/// Preserves the last valid foreground process for up to `FOREGROUND_MISS_GRACE_MS` (5000 ms)
/// when Windows transiently reports no foreground window (e.g. UAC transition, Alt-Tab blink,
/// or brief empty HWND).
#[derive(Debug, Default, Clone)]
pub struct ForegroundMissCache {
    last_process: Option<ProcessInfo>,
    miss_started_at: Option<u64>,
    grace_ms: u64,
}

impl ForegroundMissCache {
    pub fn new() -> Self {
        Self::with_grace_ms(FOREGROUND_MISS_GRACE_MS)
    }

    pub fn with_grace_ms(grace_ms: u64) -> Self {
        Self {
            last_process: None,
            miss_started_at: None,
            grace_ms,
        }
    }

    pub fn update(&mut self, observed: Option<ProcessInfo>, now_ms: u64) -> Option<ProcessInfo> {
        if let Some(proc_info) = observed.filter(|p| !p.process_name.trim().is_empty()) {
            self.last_process = Some(proc_info.clone());
            self.miss_started_at = None;
            return Some(proc_info);
        }

        if self.last_process.is_some() {
            let started = *self.miss_started_at.get_or_insert(now_ms);
            if now_ms.saturating_sub(started) < self.grace_ms {
                return self.last_process.clone();
            }
            self.last_process = None;
            self.miss_started_at = None;
        }
        None
    }

    pub fn is_in_miss_grace(&self) -> bool {
        self.miss_started_at.is_some()
    }

    pub fn clear(&mut self) {
        self.last_process = None;
        self.miss_started_at = None;
    }
}

/// Parses `tasklist /fo csv /nh` output into `ProcessInfo` entries (retained for compatibility
/// testing and fallback parsing).
pub fn parse_tasklist_csv(csv: &str) -> Vec<ProcessInfo> {
    let mut results = Vec::new();
    for raw_line in csv.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("INFO:") {
            continue;
        }
        let first_field = if let Some(after_quote) = line.strip_prefix('"') {
            match after_quote.find('"') {
                Some(end) => &after_quote[..end],
                None => continue,
            }
        } else {
            line.split(',').next().unwrap_or("")
        };
        let name = normalize_process_name(first_field);
        if name.ends_with(".exe") {
            results.push(ProcessInfo {
                process_name: name,
                executable_path: None,
            });
        }
    }
    results
}

#[cfg(windows)]
pub fn query_process_image_path(pid: u32) -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 32768];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if ok && size > 0 {
            let path = String::from_utf16_lossy(&buf[..size as usize]);
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(not(windows))]
pub fn query_process_image_path(_pid: u32) -> Option<String> {
    None
}

#[cfg(windows)]
fn lookup_process_name_via_toolhelp(target_pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = None;
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                if entry.th32ProcessID == target_pid {
                    let len = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                    if !name.trim().is_empty() {
                        found = Some(name);
                    }
                    break;
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
        found
    }
}

#[cfg(windows)]
pub fn get_process_info_by_pid(pid: u32) -> Option<ProcessInfo> {
    if pid == 0 {
        return None;
    }
    if let Some(full_path) = query_process_image_path(pid) {
        let name = win32_basename(&full_path).to_string();
        if !name.is_empty() {
            return Some(ProcessInfo {
                process_name: name,
                executable_path: Some(full_path),
            });
        }
    }
    // Protected / PPL processes may refuse OpenProcess even with LIMITED_INFORMATION;
    // Toolhelp32 still exposes the bare executable filename so bare-name and safe-fallback rules match.
    let name = lookup_process_name_via_toolhelp(pid)?;
    Some(ProcessInfo {
        process_name: name,
        executable_path: None,
    })
}

#[cfg(not(windows))]
pub fn get_process_info_by_pid(_pid: u32) -> Option<ProcessInfo> {
    None
}

#[cfg(windows)]
pub fn get_process_info_for_hwnd(hwnd: windows::Win32::Foundation::HWND) -> Option<ProcessInfo> {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        get_process_info_by_pid(pid)
    }
}

#[cfg(windows)]
pub fn get_foreground_process_snapshot() -> Option<ProcessInfo> {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let hwnd = unsafe { GetForegroundWindow() };
    get_process_info_for_hwnd(hwnd)
}

#[cfg(not(windows))]
pub fn get_foreground_process_snapshot() -> Option<ProcessInfo> {
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundObservation {
    pub process: Option<ProcessInfo>,
    /// `true` when `GetForegroundWindow()` returned a non-null HWND that resolved cleanly
    /// and matched the expected `EVENT_SYSTEM_FOREGROUND` HWND (so no delayed settle check is needed).
    pub certain: bool,
}

/// Pure helper determining whether a foreground lookup is certain enough to skip
/// a delayed post-transition settle re-check.
pub fn is_foreground_observation_certain(
    actual_fg_hwnd: isize,
    expected_fg_hwnd: Option<isize>,
    resolved_from_actual_fg: bool,
) -> bool {
    if !resolved_from_actual_fg || actual_fg_hwnd == 0 {
        return false;
    }
    match expected_fg_hwnd {
        Some(exp) if exp != 0 => actual_fg_hwnd == exp,
        _ => false,
    }
}

#[cfg(windows)]
pub fn observe_foreground_process(expected_fg_hwnd: Option<isize>) -> ForegroundObservation {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let fg_hwnd = unsafe { GetForegroundWindow() };
    let fg_raw = fg_hwnd.0 as isize;
    if fg_raw != 0 {
        if let Some(info) = get_process_info_for_hwnd(fg_hwnd) {
            return ForegroundObservation {
                process: Some(info),
                certain: is_foreground_observation_certain(fg_raw, expected_fg_hwnd, true),
            };
        }
    }
    if let Some(exp) = expected_fg_hwnd.filter(|&h| h != 0) {
        let process = get_process_info_for_hwnd(windows::Win32::Foundation::HWND(exp as *mut _));
        return ForegroundObservation {
            process,
            certain: false,
        };
    }
    ForegroundObservation {
        process: None,
        certain: false,
    }
}

#[cfg(not(windows))]
pub fn observe_foreground_process(_expected_fg_hwnd: Option<isize>) -> ForegroundObservation {
    ForegroundObservation {
        process: None,
        certain: false,
    }
}

#[cfg(windows)]
pub fn get_foreground_process_snapshot_with_fallback(fallback_hwnd: isize) -> Option<ProcessInfo> {
    observe_foreground_process((fallback_hwnd != 0).then_some(fallback_hwnd)).process
}

#[cfg(not(windows))]
pub fn get_foreground_process_snapshot_with_fallback(_fallback_hwnd: isize) -> Option<ProcessInfo> {
    None
}

#[cfg(windows)]
pub fn get_running_processes() -> std::io::Result<Vec<ProcessInfo>> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut processes = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
            .map_err(|e| std::io::Error::other(format!("CreateToolhelp32Snapshot failed: {e}")))?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if !name.trim().is_empty() {
                    let executable_path = query_process_image_path(entry.th32ProcessID);
                    processes.push(ProcessInfo {
                        process_name: name,
                        executable_path,
                    });
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    Ok(processes)
}

#[cfg(not(windows))]
pub fn get_running_processes() -> std::io::Result<Vec<ProcessInfo>> {
    Ok(Vec::new())
}
