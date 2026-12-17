use crate::hardware::devices::{classify_known_mouse, MouseIdentity};

pub const SWITCH_MOTION_THRESHOLD: i64 = 3;
pub const SWITCH_CANDIDATE_WINDOW_MS: u64 = 50;
pub const RESUME_GAP_MS: u64 = 250;
pub const HEARTBEAT_INTERVAL_MS: u64 = 1000;

/// Extracts `(vendor_id, product_id)` from a Windows HID/USB device interface path
/// such as `\\?\HID#VID_3710&PID_5406&MI_00#...`.
pub fn parse_vid_pid_from_device_path(path: &str) -> Option<(u16, u16)> {
    let upper = path.to_ascii_uppercase();
    let vid = extract_hex_tag(&upper, "VID_")?;
    let pid = extract_hex_tag(&upper, "PID_")?;
    Some((vid, pid))
}

fn extract_hex_tag(upper: &str, tag: &str) -> Option<u16> {
    let mut start = 0;
    while let Some(idx) = upper[start..].find(tag) {
        let abs = start + idx;
        let left_ok = abs == 0 || matches!(upper.as_bytes()[abs - 1], b'#' | b'&' | b'\\');
        let val_start = abs + tag.len();
        let val_end = val_start + 4;
        if left_ok && val_end <= upper.len() {
            let right_ok =
                val_end == upper.len() || matches!(upper.as_bytes()[val_end], b'&' | b'#' | b'\\');
            if right_ok {
                if let Ok(parsed) = u16::from_str_radix(&upper[val_start..val_end], 16) {
                    return Some(parsed);
                }
            }
        }
        start = abs + 1;
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawMouseEvent {
    Ready,
    DeviceChange,
    Mouse {
        device_path: String,
        identity: Option<MouseIdentity>,
    },
    InputHeartbeat {
        device_path: String,
        identity: Option<MouseIdentity>,
    },
}

/// Pure-Rust state machine reproducing `watch-raw-mouse-input.ps1` debounce, handoff,
/// resume-gap, and 1000 ms continuous-motion heartbeat behavior for 4/8 kHz mice.
#[derive(Debug, Default)]
pub struct RawMouseFilter {
    active_device_name: Option<String>,
    active_device_last_input_ms: u64,
    last_heartbeat_ms: u64,
    candidate_device_name: Option<String>,
    candidate_started_ms: u64,
    candidate_motion: i64,
}

impl RawMouseFilter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a raw Win32 `RAWMOUSE` packet (`motion = |lLastX| + |lLastY|`, `button_flags = usButtonFlags`).
    pub fn process_packet(
        &mut self,
        device_path: &str,
        motion: i64,
        button_flags: u16,
        now_ms: u64,
    ) -> Option<RawMouseEvent> {
        if motion == 0 && button_flags == 0 {
            return None;
        }
        let identity = parse_vid_pid_from_device_path(device_path)
            .and_then(|(v, p)| classify_known_mouse(v, p, None));

        if let Some(active) = &self.active_device_name {
            if active.eq_ignore_ascii_case(device_path) {
                let gap = now_ms.saturating_sub(self.active_device_last_input_ms);
                self.active_device_last_input_ms = now_ms;
                self.reset_candidate();
                if gap >= RESUME_GAP_MS {
                    self.last_heartbeat_ms = now_ms;
                    return Some(RawMouseEvent::Mouse {
                        device_path: device_path.to_string(),
                        identity,
                    });
                }
                if now_ms.saturating_sub(self.last_heartbeat_ms) >= HEARTBEAT_INTERVAL_MS {
                    self.last_heartbeat_ms = now_ms;
                    return Some(RawMouseEvent::InputHeartbeat {
                        device_path: device_path.to_string(),
                        identity,
                    });
                }
                return None;
            }
        }

        if button_flags != 0 {
            self.activate(device_path, now_ms);
            return Some(RawMouseEvent::Mouse {
                device_path: device_path.to_string(),
                identity,
            });
        }

        let same_candidate = self
            .candidate_device_name
            .as_deref()
            .map(|c| c.eq_ignore_ascii_case(device_path))
            .unwrap_or(false);
        if !same_candidate
            || now_ms.saturating_sub(self.candidate_started_ms) > SWITCH_CANDIDATE_WINDOW_MS
        {
            self.candidate_device_name = Some(device_path.to_string());
            self.candidate_started_ms = now_ms;
            self.candidate_motion = 0;
        }
        self.candidate_motion = self.candidate_motion.saturating_add(motion);
        if self.candidate_motion >= SWITCH_MOTION_THRESHOLD {
            self.activate(device_path, now_ms);
            return Some(RawMouseEvent::Mouse {
                device_path: device_path.to_string(),
                identity,
            });
        }
        None
    }

    fn activate(&mut self, device_path: &str, now_ms: u64) {
        self.active_device_name = Some(device_path.to_string());
        self.active_device_last_input_ms = now_ms;
        self.last_heartbeat_ms = now_ms;
        self.reset_candidate();
    }

    fn reset_candidate(&mut self) {
        self.candidate_device_name = None;
        self.candidate_started_ms = 0;
        self.candidate_motion = 0;
    }
}

/// Parses a `WM_INPUT` `LPARAM` directly inside a Win32 window procedure and feeds `filter`.
#[cfg(windows)]
pub fn handle_wm_input(
    lparam: windows::Win32::Foundation::LPARAM,
    filter: &mut RawMouseFilter,
    now_ms: u64,
) -> Option<RawMouseEvent> {
    use windows::Win32::UI::Input::{
        GetRawInputData, GetRawInputDeviceInfoW, HRAWINPUT, RAWINPUT, RAWINPUTHEADER,
        RIDI_DEVICENAME, RID_INPUT, RIM_TYPEMOUSE,
    };

    let hraw = HRAWINPUT(lparam.0 as *mut _);
    let header_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let mut size = 0u32;
    unsafe {
        if GetRawInputData(hraw, RID_INPUT, None, &mut size, header_size) == u32::MAX {
            return None;
        }
        if (size as usize)
            < std::mem::size_of::<RAWINPUTHEADER>()
                + std::mem::size_of::<windows::Win32::UI::Input::RAWMOUSE>()
        {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let copied = GetRawInputData(
            hraw,
            RID_INPUT,
            Some(buf.as_mut_ptr() as *mut _),
            &mut size,
            header_size,
        );
        if copied == u32::MAX || (copied as usize) < std::mem::size_of::<RAWINPUTHEADER>() {
            return None;
        }
        let raw = &*(buf.as_ptr() as *const RAWINPUT);
        if raw.header.dwType != RIM_TYPEMOUSE.0 || raw.header.hDevice.0.is_null() {
            return None;
        }
        let mouse = &raw.data.mouse;
        let button_flags = mouse.Anonymous.Anonymous.usButtonFlags;
        let motion = i64::from(mouse.lLastX).abs() + i64::from(mouse.lLastY).abs();
        if motion == 0 && button_flags == 0 {
            return None;
        }

        let mut chars = 0u32;
        if GetRawInputDeviceInfoW(Some(raw.header.hDevice), RIDI_DEVICENAME, None, &mut chars)
            == u32::MAX
            || chars == 0
        {
            return None;
        }
        let mut name_buf = vec![0u16; chars as usize];
        let written = GetRawInputDeviceInfoW(
            Some(raw.header.hDevice),
            RIDI_DEVICENAME,
            Some(name_buf.as_mut_ptr() as *mut _),
            &mut chars,
        );
        if written == u32::MAX {
            return None;
        }
        let nul = name_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(name_buf.len());
        let device_path = String::from_utf16_lossy(&name_buf[..nul]);
        filter.process_packet(&device_path, motion, button_flags, now_ms)
    }
}

/// Registers `hwnd` for background Raw Mouse Input (`RIDEV_INPUTSINK | RIDEV_DEVNOTIFY`)
/// plus `WM_DEVICECHANGE` HID arrival/removal notifications.
#[cfg(windows)]
pub fn register_raw_mouse_input(hwnd: windows::Win32::Foundation::HWND) -> Result<(), String> {
    use windows::Win32::UI::Input::{
        RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_DEVNOTIFY, RIDEV_INPUTSINK,
    };
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
        hwndTarget: hwnd,
    };
    unsafe {
        RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32)
            .map_err(|e| format!("RegisterRawInputDevices failed: {e}"))
    }
}
