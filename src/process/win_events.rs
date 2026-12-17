#[cfg(windows)]
use std::cell::RefCell;

#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS,
};

#[cfg(windows)]
thread_local! {
    static FOREGROUND_CALLBACK: RefCell<Option<Box<dyn Fn()>>> = RefCell::new(None);
}

#[cfg(windows)]
unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    FOREGROUND_CALLBACK.with(|slot| {
        if let Some(cb) = slot.borrow().as_ref() {
            cb();
        }
    });
}

/// RAII wrapper around Win32 `SetWinEventHook` for instant foreground window notifications
/// on the UI message thread (replaces the 1000 ms PowerShell foreground polling loop).
pub struct ForegroundEventHook {
    #[cfg(windows)]
    fg_hook: HWINEVENTHOOK,
    #[cfg(windows)]
    restore_hook: HWINEVENTHOOK,
}

impl ForegroundEventHook {
    #[cfg(windows)]
    pub fn install(on_change: impl Fn() + 'static) -> Option<Self> {
        FOREGROUND_CALLBACK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(on_change));
        });
        unsafe {
            let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            let fg_hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(win_event_proc),
                0,
                0,
                flags,
            );
            let restore_hook = SetWinEventHook(
                EVENT_SYSTEM_MINIMIZEEND,
                EVENT_SYSTEM_MINIMIZEEND,
                None,
                Some(win_event_proc),
                0,
                0,
                flags,
            );
            if fg_hook.0.is_null() {
                if !restore_hook.0.is_null() {
                    let _ = UnhookWinEvent(restore_hook);
                }
                FOREGROUND_CALLBACK.with(|slot| {
                    *slot.borrow_mut() = None;
                });
                return None;
            }
            Some(Self {
                fg_hook,
                restore_hook,
            })
        }
    }

    #[cfg(not(windows))]
    pub fn install(_on_change: impl Fn() + 'static) -> Option<Self> {
        None
    }
}

impl Drop for ForegroundEventHook {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            if !self.fg_hook.0.is_null() {
                let _ = UnhookWinEvent(self.fg_hook);
            }
            if !self.restore_hook.0.is_null() {
                let _ = UnhookWinEvent(self.restore_hook);
            }
            FOREGROUND_CALLBACK.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }
}
