#[cfg(windows)]
use std::cell::RefCell;

#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
    EVENT_SYSTEM_SWITCHEND, WINEVENT_OUTOFCONTEXT,
};

#[cfg(windows)]
type ForegroundCallback = Box<dyn Fn(u32, isize)>;

#[cfg(windows)]
thread_local! {
    static FOREGROUND_CALLBACK: RefCell<Option<ForegroundCallback>> = RefCell::new(None);
}

#[cfg(windows)]
unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    FOREGROUND_CALLBACK.with(|slot| {
        if let Some(cb) = slot.borrow().as_ref() {
            cb(event, hwnd.0 as isize);
        }
    });
}

/// RAII wrapper around Win32 `SetWinEventHook` for instant foreground window notifications
/// on the UI message thread (replaces the 1000 ms PowerShell foreground polling loop).
pub struct ForegroundEventHook {
    #[cfg(windows)]
    hooks: Vec<HWINEVENTHOOK>,
}

impl ForegroundEventHook {
    #[cfg(windows)]
    pub fn install(on_change: impl Fn(u32, isize) + 'static) -> Option<Self> {
        FOREGROUND_CALLBACK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(on_change));
        });
        unsafe {
            // Do NOT set WINEVENT_SKIPOWNPROCESS: focusing RAPR's own Settings window or tray
            // menu while a game was active must still trigger a desktop-rate foreground check.
            let flags = WINEVENT_OUTOFCONTEXT;
            let events = [
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_SWITCHEND,
                EVENT_SYSTEM_MINIMIZESTART,
                EVENT_SYSTEM_MINIMIZEEND,
            ];
            let mut hooks = Vec::with_capacity(events.len());
            for ev in events {
                let hook = SetWinEventHook(ev, ev, None, Some(win_event_proc), 0, 0, flags);
                if !hook.0.is_null() {
                    hooks.push(hook);
                }
            }
            if hooks.is_empty() {
                FOREGROUND_CALLBACK.with(|slot| {
                    *slot.borrow_mut() = None;
                });
                return None;
            }
            Some(Self { hooks })
        }
    }

    #[cfg(not(windows))]
    pub fn install(_on_change: impl Fn(u32, isize) + 'static) -> Option<Self> {
        None
    }
}

impl Drop for ForegroundEventHook {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            for hook in self.hooks.drain(..) {
                if !hook.0.is_null() {
                    let _ = UnhookWinEvent(hook);
                }
            }
            FOREGROUND_CALLBACK.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }
}
