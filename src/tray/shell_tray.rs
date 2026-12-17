pub const TRAY_MAX_TOOLTIP_UTF16: usize = 127;

pub const MENU_ID_SETTINGS: u32 = 1001;
pub const MENU_ID_TOGGLE_ENABLED: u32 = 1002;
pub const MENU_ID_PICK_WINDOW: u32 = 1003;
pub const MENU_ID_CHECK_UPDATES: u32 = 1004;
pub const MENU_ID_EXIT: u32 = 1005;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuState {
    pub detection_enabled: bool,
    pub picking_window: bool,
    pub update_label: String,
    pub update_enabled: bool,
}

impl Default for TrayMenuState {
    fn default() -> Self {
        Self {
            detection_enabled: true,
            picking_window: false,
            update_label: "Check for Updates".to_string(),
            update_enabled: true,
        }
    }
}

/// Safely truncates a tooltip string so its UTF-16 encoding fits within `NOTIFYICONDATAW.szTip`
/// (127 UTF-16 code units + NUL terminator), never splitting a UTF-16 surrogate pair.
pub fn encode_tray_tooltip_utf16(tooltip: &str) -> Vec<u16> {
    let mut units = Vec::with_capacity(128);
    for ch in tooltip.chars() {
        let mut tmp = [0u16; 2];
        let encoded = ch.encode_utf16(&mut tmp);
        if units.len() + encoded.len() > TRAY_MAX_TOOLTIP_UTF16 {
            break;
        }
        units.extend_from_slice(encoded);
    }
    units.push(0);
    units
}

pub fn compose_tray_tooltip(
    primary_line: &str,
    mouse_telemetry_line: Option<&str>,
    turbo_ambiguity: bool,
) -> String {
    let mut lines: Vec<&str> = Vec::new();
    if !primary_line.trim().is_empty() {
        lines.push(primary_line);
    }
    if let Some(tel) = mouse_telemetry_line.filter(|s| !s.trim().is_empty()) {
        lines.push(tel);
    }
    if turbo_ambiguity {
        lines.push("Turbo off: matching game copies have different Turbo settings");
    }
    lines.join("\n")
}

#[cfg(windows)]
pub mod win32_tray {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, PostMessageW,
        RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenuEx, HICON, MF_CHECKED,
        MF_GRAYED, MF_STRING, MF_UNCHECKED, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, WM_NULL,
    };

    pub const WM_TRAY_ICON: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 10;

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn register_taskbar_created_msg() -> u32 {
        let name = to_wide("TaskbarCreated");
        unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) }
    }

    pub struct ShellTrayIcon {
        hwnd: HWND,
        uid: u32,
        current_icon: Option<HICON>,
        current_tooltip: String,
        added: bool,
    }

    impl ShellTrayIcon {
        pub fn new(hwnd: HWND, initial_icon: HICON, tooltip: &str) -> Result<Self, String> {
            let mut tray = Self {
                hwnd,
                uid: 1,
                current_icon: Some(initial_icon),
                current_tooltip: tooltip.to_string(),
                added: false,
            };
            tray.add_to_shell()?;
            Ok(tray)
        }

        pub fn add_to_shell(&mut self) -> Result<(), String> {
            let nid = self.build_nid();
            let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
            if ok.as_bool() {
                self.added = true;
                Ok(())
            } else {
                Err("Shell_NotifyIconW(NIM_ADD) failed".to_string())
            }
        }

        pub fn update(&mut self, new_icon: Option<HICON>, tooltip: &str) {
            if let Some(hicon) = new_icon {
                if let Some(old) = self.current_icon.replace(hicon) {
                    unsafe {
                        let _ = DestroyIcon(old);
                    }
                }
            }
            self.current_tooltip = tooltip.to_string();
            if self.added {
                let nid = self.build_nid();
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                }
            }
        }

        pub fn show_context_menu(&self, state: &TrayMenuState) -> Option<u32> {
            unsafe {
                let hmenu = CreatePopupMenu().ok()?;

                let settings_w = to_wide("Settings");
                let _ = AppendMenuW(
                    hmenu,
                    MF_STRING,
                    MENU_ID_SETTINGS as usize,
                    PCWSTR(settings_w.as_ptr()),
                );

                let enabled_label = if state.detection_enabled {
                    "Enabled"
                } else {
                    "Disabled"
                };
                let enabled_w = to_wide(enabled_label);
                let enabled_flags = MF_STRING
                    | if state.detection_enabled {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    };
                let _ = AppendMenuW(
                    hmenu,
                    enabled_flags,
                    MENU_ID_TOGGLE_ENABLED as usize,
                    PCWSTR(enabled_w.as_ptr()),
                );

                let pick_label = if state.picking_window {
                    "Pick Window: press F3"
                } else {
                    "Pick Window (F3 in game)"
                };
                let pick_w = to_wide(pick_label);
                let pick_flags = MF_STRING
                    | if state.picking_window {
                        MF_GRAYED
                    } else {
                        windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS(0)
                    };
                let _ = AppendMenuW(
                    hmenu,
                    pick_flags,
                    MENU_ID_PICK_WINDOW as usize,
                    PCWSTR(pick_w.as_ptr()),
                );

                let update_w = to_wide(&state.update_label);
                let update_flags = MF_STRING
                    | if !state.update_enabled {
                        MF_GRAYED
                    } else {
                        windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS(0)
                    };
                let _ = AppendMenuW(
                    hmenu,
                    update_flags,
                    MENU_ID_CHECK_UPDATES as usize,
                    PCWSTR(update_w.as_ptr()),
                );

                let exit_w = to_wide("Exit");
                let _ = AppendMenuW(
                    hmenu,
                    MF_STRING,
                    MENU_ID_EXIT as usize,
                    PCWSTR(exit_w.as_ptr()),
                );

                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = SetForegroundWindow(self.hwnd);
                let cmd = TrackPopupMenuEx(
                    hmenu,
                    (TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD).0,
                    pt.x,
                    pt.y,
                    self.hwnd,
                    None,
                );
                let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                let _ = DestroyMenu(hmenu);

                if cmd.0 > 0 {
                    Some(cmd.0 as u32)
                } else {
                    None
                }
            }
        }

        fn build_nid(&self) -> NOTIFYICONDATAW {
            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: self.uid,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: WM_TRAY_ICON,
                hIcon: self.current_icon.unwrap_or_default(),
                ..Default::default()
            };
            let tip_utf16 = encode_tray_tooltip_utf16(&self.current_tooltip);
            let copy_len = tip_utf16.len().min(nid.szTip.len());
            nid.szTip[..copy_len].copy_from_slice(&tip_utf16[..copy_len]);
            nid
        }

        pub fn remove(&mut self) {
            if self.added {
                let nid = self.build_nid();
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                }
                self.added = false;
            }
            if let Some(icon) = self.current_icon.take() {
                unsafe {
                    let _ = DestroyIcon(icon);
                }
            }
        }
    }

    impl Drop for ShellTrayIcon {
        fn drop(&mut self) {
            self.remove();
        }
    }
}
