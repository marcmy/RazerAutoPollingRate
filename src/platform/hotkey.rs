pub const HOTKEY_ID_PICK_WINDOW: i32 = 1;

#[cfg(windows)]
pub fn register_pick_window_f3(hwnd: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, HOT_KEY_MODIFIERS, VK_F3};
    unsafe {
        RegisterHotKey(
            Some(hwnd),
            HOTKEY_ID_PICK_WINDOW,
            HOT_KEY_MODIFIERS(0),
            u32::from(VK_F3.0),
        )
        .is_ok()
    }
}

#[cfg(windows)]
pub fn unregister_pick_window_f3(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID_PICK_WINDOW);
    }
}

#[cfg(not(windows))]
pub fn register_pick_window_f3(_hwnd: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn unregister_pick_window_f3(_hwnd: isize) {}
