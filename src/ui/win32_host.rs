use crate::ui::theme::AppPalette;

#[derive(Debug, Clone)]
pub struct WindowConfig {
    pub title: String,
    pub width: i32,
    pub height: i32,
    pub min_width: Option<i32>,
    pub min_height: Option<i32>,
    pub resizable: bool,
    pub minimizable: bool,
    pub maximizable: bool,
    pub closable: bool,
    pub always_on_top: bool,
}

/// Tells egui about the modifier keys only when they changed. egui answers any event by asking for
/// another frame, so sending this with every frame would redraw the window forever.
pub fn modifiers_event(
    known: &mut Option<egui::Modifiers>,
    now: egui::Modifiers,
) -> Option<egui::Event> {
    (known.replace(now) != Some(now)).then_some(egui::Event::ModifiersChanged(now))
}

pub trait EguiWindowContent {
    fn ui(&mut self, root: &mut egui::Ui, palette: &AppPalette, hwnd: isize) -> WindowControl;
    fn on_closed(&mut self) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowControl {
    pub close_requested: bool,
    /// Optional taskbar progress `(completed, total)` or `None` for normal/no bar.
    /// `Some((u64::MAX, u64::MAX))` sets indeterminate taskbar progress.
    pub taskbar_progress: Option<(u64, u64)>,
}

#[cfg(windows)]
pub mod win32_impl {
    use super::*;
    use std::cell::RefCell;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Once;
    use std::time::{Duration, Instant};

    use egui::{Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput, Rect};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
        InvalidateRect, SelectObject, ValidateRect, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HBITMAP, HDC, PAINTSTRUCT, SRCCOPY,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, ReleaseCapture, SetCapture, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END,
        VK_ESCAPE, VK_HOME, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT,
        VK_SPACE, VK_TAB, VK_UP,
    };
    use windows::Win32::UI::Shell::{
        ITaskbarList3, TaskbarList, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMetrics,
        GetWindowLongPtrW, KillTimer, LoadCursorW, LoadIconW, PostMessageW, RegisterClassExW,
        SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_IBEAM,
        IDC_SIZEALL, IDC_SIZENS, IDC_SIZEWE, MINMAXINFO, SM_CXSCREEN, SM_CYSCREEN, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SW_RESTORE, SW_SHOW, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY,
        WM_DPICHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
        WM_MOUSEWHEEL, WM_NCCREATE, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR,
        WM_SETFOCUS, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSEXW, WS_CAPTION,
        WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_THICKFRAME,
    };

    use crate::platform::dialogs::open_external_url;
    use crate::ui::rasterizer::SoftwareRenderer;
    use crate::ui::theme::{
        apply_dwm_dark_titlebar, configure_egui_context, system_prefers_dark_mode,
    };

    const WINDOW_CLASS_NAME: &str = "RAPR_NativeEguiWindowClass";
    const TIMER_REPAINT: usize = 1;
    const CF_UNICODETEXT: u32 = 13;
    const WM_APP_FORCE_CLOSE: u32 = WM_APP + 2;

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// The shortest time between two redraws.
    const FRAME: Duration = Duration::from_millis(16);

    struct DibSurface {
        width: usize,
        height: usize,
        hdc: HDC,
        hbm: HBITMAP,
        bits: *mut u8,
    }

    impl DibSurface {
        fn new(width: usize, height: usize) -> Option<Self> {
            if width == 0 || height == 0 {
                return None;
            }
            unsafe {
                let hdc = CreateCompatibleDC(None);
                if hdc.0.is_null() {
                    return None;
                }
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: width as i32,
                        biHeight: -(height as i32), // top-down BGRA
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                let Ok(hbm) =
                    CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
                else {
                    let _ = DeleteDC(hdc);
                    return None;
                };
                if bits_ptr.is_null() {
                    let _ = DeleteObject(hbm.into());
                    let _ = DeleteDC(hdc);
                    return None;
                }
                SelectObject(hdc, hbm.into());
                Some(Self {
                    width,
                    height,
                    hdc,
                    hbm,
                    bits: bits_ptr as *mut u8,
                })
            }
        }

        fn pixels_mut(&mut self) -> &mut [u8] {
            unsafe { std::slice::from_raw_parts_mut(self.bits, self.width * self.height * 4) }
        }
    }

    impl Drop for DibSurface {
        fn drop(&mut self) {
            unsafe {
                let _ = DeleteObject(self.hbm.into());
                let _ = DeleteDC(self.hdc);
            }
        }
    }

    struct HostState {
        config: WindowConfig,
        ctx: egui::Context,
        palette: AppPalette,
        renderer: SoftwareRenderer,
        surface: Option<DibSurface>,
        events: Vec<Event>,
        /// The modifier keys egui was last told about, if it still holds that state.
        known_modifiers: Option<egui::Modifiers>,
        start_time: Instant,
        last_paint: Option<Instant>,
        /// A `TIMER_REPAINT` of at most one frame is already running.
        repaint_soon: bool,
        dpi: u32,
        current_cursor: egui::CursorIcon,
        pending_high_surrogate: Option<u16>,
        taskbar: Option<ITaskbarList3>,
        content: Box<dyn EguiWindowContent>,
    }

    impl HostState {
        fn pixels_per_point(&self) -> f32 {
            (self.dpi as f32 / 96.0).max(1.0)
        }

        fn ensure_surface(&mut self, w: usize, h: usize) {
            let needs_new = self
                .surface
                .as_ref()
                .map(|s| s.width != w || s.height != h)
                .unwrap_or(true);
            if needs_new {
                self.surface = DibSurface::new(w, h);
                self.renderer.forget_last_frame();
            }
        }

        fn paint_hwnd(&mut self, hwnd: HWND) {
            unsafe {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let w = (rc.right - rc.left).max(0) as usize;
                let h = (rc.bottom - rc.top).max(0) as usize;
                if w == 0 || h == 0 {
                    let _ = ValidateRect(Some(hwnd), None);
                    return;
                }

                let ppp = self.pixels_per_point();
                let mut events = std::mem::take(&mut self.events);
                events.extend(modifiers_event(
                    &mut self.known_modifiers,
                    current_modifiers(),
                ));
                let raw_input = RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        Pos2::ZERO,
                        egui::vec2(w as f32 / ppp, h as f32 / ppp),
                    )),
                    time: Some(self.start_time.elapsed().as_secs_f64()),
                    events,
                    ..Default::default()
                };
                self.ctx.set_pixels_per_point(ppp);

                let mut control = WindowControl::default();
                let palette = self.palette;
                let content = &mut self.content;
                let hwnd_raw = hwnd.0 as isize;
                let mut full_output = self.ctx.run_ui(raw_input, |root| {
                    control = content.ui(root, &palette, hwnd_raw);
                });

                self.current_cursor = full_output.platform_output.cursor_icon;
                for cmd in &full_output.platform_output.commands {
                    match cmd {
                        egui::OutputCommand::CopyText(text) => {
                            set_clipboard_text(hwnd, text);
                        }
                        egui::OutputCommand::OpenUrl(open) => {
                            let _ = open_external_url(&open.url);
                        }
                        _ => {}
                    }
                }

                if let Some(progress) = control.taskbar_progress {
                    self.update_taskbar_progress(hwnd, progress);
                }

                self.renderer
                    .apply_textures_delta(&mut full_output.textures_delta);
                let primitives = self.ctx.tessellate(full_output.shapes, ppp);
                self.ensure_surface(w, h);

                let clear_bgra = self.palette.clear_bgra();
                if let Some(surface) = &mut self.surface {
                    self.renderer.paint_if_changed(
                        w,
                        h,
                        ppp,
                        clear_bgra,
                        primitives,
                        surface.pixels_mut(),
                    );
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let _ = BitBlt(
                        hdc,
                        0,
                        0,
                        w as i32,
                        h as i32,
                        Some(surface.hdc),
                        0,
                        0,
                        SRCCOPY,
                    );
                    let _ = EndPaint(hwnd, &ps);
                }

                self.renderer.free_textures(&mut full_output.textures_delta);

                if control.close_requested {
                    // Post asynchronously so DestroyWindow/WM_DESTROY runs outside `paint_hwnd`.
                    let _ = PostMessageW(Some(hwnd), WM_APP_FORCE_CLOSE, WPARAM(0), LPARAM(0));
                    return;
                }

                // Event-driven repaint scheduling: ZERO timers when UI is idle!
                let repaint_delay = full_output
                    .viewport_output
                    .get(&egui::ViewportId::ROOT)
                    .map(|v| v.repaint_delay)
                    .unwrap_or(Duration::MAX);
                let _ = KillTimer(Some(hwnd), TIMER_REPAINT);
                self.last_paint = Some(Instant::now());
                self.repaint_soon = repaint_delay <= FRAME;
                if self.repaint_soon {
                    let _ = SetTimer(Some(hwnd), TIMER_REPAINT, FRAME.as_millis() as u32, None);
                } else if repaint_delay < Duration::from_secs(3600) {
                    let ms = repaint_delay.as_millis().clamp(16, 60_000) as u32;
                    let _ = SetTimer(Some(hwnd), TIMER_REPAINT, ms, None);
                }
            }
        }

        fn update_taskbar_progress(&mut self, hwnd: HWND, progress: (u64, u64)) {
            if self.taskbar.is_none() {
                unsafe {
                    if let Ok(tb) =
                        CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_ALL)
                    {
                        if tb.HrInit().is_ok() {
                            self.taskbar = Some(tb);
                        }
                    }
                }
            }
            if let Some(tb) = &self.taskbar {
                unsafe {
                    if progress == (u64::MAX, u64::MAX) {
                        let _ = tb.SetProgressState(hwnd, TBPF_INDETERMINATE);
                    } else if progress.1 == 0 {
                        let _ = tb.SetProgressState(hwnd, TBPF_NOPROGRESS);
                    } else {
                        let _ = tb.SetProgressState(hwnd, TBPF_NORMAL);
                        let _ = tb.SetProgressValue(hwnd, progress.0, progress.1);
                    }
                }
            }
        }
    }

    fn current_modifiers() -> Modifiers {
        unsafe {
            let shift = (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0;
            let ctrl = (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0;
            let alt = (GetKeyState(i32::from(VK_MENU.0)) as u16 & 0x8000) != 0;
            Modifiers {
                alt,
                ctrl,
                shift,
                mac_cmd: false,
                command: ctrl,
            }
        }
    }

    fn vk_to_egui_key(vk: u16) -> Option<Key> {
        match vk {
            x if x == VK_BACK.0 => Some(Key::Backspace),
            x if x == VK_TAB.0 => Some(Key::Tab),
            x if x == VK_RETURN.0 => Some(Key::Enter),
            x if x == VK_ESCAPE.0 => Some(Key::Escape),
            x if x == VK_SPACE.0 => Some(Key::Space),
            x if x == VK_PRIOR.0 => Some(Key::PageUp),
            x if x == VK_NEXT.0 => Some(Key::PageDown),
            x if x == VK_END.0 => Some(Key::End),
            x if x == VK_HOME.0 => Some(Key::Home),
            x if x == VK_LEFT.0 => Some(Key::ArrowLeft),
            x if x == VK_UP.0 => Some(Key::ArrowUp),
            x if x == VK_RIGHT.0 => Some(Key::ArrowRight),
            x if x == VK_DOWN.0 => Some(Key::ArrowDown),
            x if x == VK_DELETE.0 => Some(Key::Delete),
            0x41 => Some(Key::A),
            0x43 => Some(Key::C),
            0x56 => Some(Key::V),
            0x58 => Some(Key::X),
            0x5A => Some(Key::Z),
            _ => None,
        }
    }

    fn get_clipboard_text(hwnd: HWND) -> Option<String> {
        unsafe {
            if OpenClipboard(Some(hwnd)).is_err() {
                return None;
            }
            let text = (|| -> Option<String> {
                let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
                let ptr = GlobalLock(windows::Win32::Foundation::HGLOBAL(handle.0)) as *const u16;
                if ptr.is_null() {
                    return None;
                }
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let out = String::from_utf16_lossy(slice);
                let _ = GlobalUnlock(windows::Win32::Foundation::HGLOBAL(handle.0));
                Some(out)
            })();
            let _ = CloseClipboard();
            text
        }
    }

    fn set_clipboard_text(hwnd: HWND, text: &str) {
        let wide = to_wide(text);
        let byte_len = wide.len() * 2;
        unsafe {
            if OpenClipboard(Some(hwnd)).is_err() {
                return;
            }
            let _ = EmptyClipboard();
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) {
                let ptr = GlobalLock(hmem) as *mut u16;
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(
                        CF_UNICODETEXT,
                        Some(windows::Win32::Foundation::HANDLE(hmem.0)),
                    );
                }
            }
            let _ = CloseClipboard();
        }
    }

    fn mouse_pos_from_lparam(lparam: LPARAM, ppp: f32) -> Pos2 {
        let x = (lparam.0 & 0xFFFF) as i16 as f32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        Pos2::new(x / ppp, y / ppp)
    }

    fn request_repaint(hwnd: HWND) {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_NCCREATE {
            let cs = &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<HostState>;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        if msg == WM_APP_FORCE_CLOSE {
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }

        if msg == WM_DESTROY {
            let _ = KillTimer(Some(hwnd), TIMER_REPAINT);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let boxed = Box::from_raw(ptr);
            let mut host = boxed.into_inner();
            host.content.on_closed();
            // Dropping `host` frees egui::Context, SoftwareRenderer, textures, and DibSurface!
            drop(host);
            return LRESULT(0);
        }

        if msg == WM_CLOSE {
            let closable = (*ptr)
                .try_borrow()
                .map(|s| s.config.closable)
                .unwrap_or(false);
            if !closable {
                return LRESULT(0);
            }
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }

        if msg == WM_SETCURSOR {
            // Only override cursor inside the client area (HTCLIENT == 1)
            if (lparam.0 & 0xFFFF) as u32 == 1 {
                if let Ok(state) = (*ptr).try_borrow() {
                    let cursor_res = match state.current_cursor {
                        egui::CursorIcon::PointingHand => IDC_HAND,
                        egui::CursorIcon::Text => IDC_IBEAM,
                        egui::CursorIcon::ResizeHorizontal => IDC_SIZEWE,
                        egui::CursorIcon::ResizeVertical => IDC_SIZENS,
                        egui::CursorIcon::Move
                        | egui::CursorIcon::Grab
                        | egui::CursorIcon::Grabbing => IDC_SIZEALL,
                        _ => IDC_ARROW,
                    };
                    drop(state);
                    if let Ok(hcur) = LoadCursorW(None, cursor_res) {
                        SetCursor(Some(hcur));
                    }
                    return LRESULT(1);
                }
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let Ok(mut state) = (*ptr).try_borrow_mut() else {
            // Re-entrant message during modal dialog (e.g. IFileOpenDialog) inside paint_hwnd:
            // validate paint rect cleanly without re-entering egui::Context::run.
            if msg == WM_PAINT {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };

        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                state.paint_hwnd(hwnd);
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == TIMER_REPAINT {
                    let _ = KillTimer(Some(hwnd), TIMER_REPAINT);
                    state.repaint_soon = false;
                    request_repaint(hwnd);
                }
                LRESULT(0)
            }
            WM_SIZE => {
                request_repaint(hwnd);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                state.dpi = new_dpi.max(96);
                let suggested = &*(lparam.0 as *const RECT);
                drop(state);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER,
                );
                request_repaint(hwnd);
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                let ppp = state.pixels_per_point();
                if let Some(mw) = state.config.min_width {
                    mmi.ptMinTrackSize.x = (mw as f32 * ppp) as i32;
                }
                if let Some(mh) = state.config.min_height {
                    mmi.ptMinTrackSize.y = (mh as f32 * ppp) as i32;
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let pos = mouse_pos_from_lparam(lparam, state.pixels_per_point());
                // Only the newest position matters, unless a click came in between.
                if let Some(Event::PointerMoved(last)) = state.events.last_mut() {
                    *last = pos;
                } else {
                    state.events.push(Event::PointerMoved(pos));
                }
                // Gaming mice report thousands of moves a second: draw at most once a frame.
                if state.last_paint.is_none_or(|t| t.elapsed() >= FRAME) {
                    request_repaint(hwnd);
                } else if !state.repaint_soon {
                    state.repaint_soon = true;
                    let _ = SetTimer(Some(hwnd), TIMER_REPAINT, FRAME.as_millis() as u32, None);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
            | WM_MBUTTONUP => {
                let pos = mouse_pos_from_lparam(lparam, state.pixels_per_point());
                let (button, pressed) = match msg {
                    WM_LBUTTONDOWN => (PointerButton::Primary, true),
                    WM_LBUTTONUP => (PointerButton::Primary, false),
                    WM_RBUTTONDOWN => (PointerButton::Secondary, true),
                    WM_RBUTTONUP => (PointerButton::Secondary, false),
                    WM_MBUTTONDOWN => (PointerButton::Middle, true),
                    _ => (PointerButton::Middle, false),
                };
                state.events.push(Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: current_modifiers(),
                });
                drop(state);
                if pressed {
                    SetCapture(hwnd);
                } else {
                    let _ = ReleaseCapture();
                }
                request_repaint(hwnd);
                LRESULT(0)
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = ((wparam.0 >> 16) as i16) as f32 / 120.0;
                let vec = if msg == WM_MOUSEWHEEL {
                    egui::vec2(0.0, delta * 3.0)
                } else {
                    egui::vec2(delta * 3.0, 0.0)
                };
                state.events.push(Event::MouseWheel {
                    unit: MouseWheelUnit::Line,
                    delta: vec,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: current_modifiers(),
                });
                request_repaint(hwnd);
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                let pressed = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                let vk = wparam.0 as u16;
                let mods = current_modifiers();
                if pressed && mods.ctrl {
                    if vk == 0x43 {
                        state.events.push(Event::Copy);
                        request_repaint(hwnd);
                        return LRESULT(0);
                    }
                    if vk == 0x58 {
                        state.events.push(Event::Cut);
                        request_repaint(hwnd);
                        return LRESULT(0);
                    }
                    if vk == 0x56 {
                        if let Some(txt) = get_clipboard_text(hwnd) {
                            state.events.push(Event::Paste(txt));
                            request_repaint(hwnd);
                        }
                        return LRESULT(0);
                    }
                }
                if let Some(key) = vk_to_egui_key(vk) {
                    let repeat = pressed && ((lparam.0 & (1 << 30)) != 0);
                    state.events.push(Event::Key {
                        key,
                        physical_key: Some(key),
                        pressed,
                        repeat,
                        modifiers: mods,
                    });
                    request_repaint(hwnd);
                }
                LRESULT(0)
            }
            WM_CHAR => {
                let unit = wparam.0 as u16;
                if (0xD800..=0xDBFF).contains(&unit) {
                    state.pending_high_surrogate = Some(unit);
                } else if (0xDC00..=0xDFFF).contains(&unit) {
                    if let Some(hi) = state.pending_high_surrogate.take() {
                        if let Ok(s) = String::from_utf16(&[hi, unit]) {
                            state.events.push(Event::Text(s));
                            request_repaint(hwnd);
                        }
                    }
                } else {
                    state.pending_high_surrogate = None;
                    if let Some(ch) = char::from_u32(u32::from(unit)) {
                        if !ch.is_control() {
                            state.events.push(Event::Text(ch.to_string()));
                            request_repaint(hwnd);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_SETFOCUS => {
                state.known_modifiers = None;
                state.events.push(Event::WindowFocused(true));
                request_repaint(hwnd);
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                state.known_modifiers = None;
                state.events.push(Event::WindowFocused(false));
                request_repaint(hwnd);
                LRESULT(0)
            }
            _ => {
                drop(state);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
    }

    fn ensure_class_registered() {
        static INIT: Once = Once::new();
        INIT.call_once(|| unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let class_w = to_wide(WINDOW_CLASS_NAME);
            #[allow(clippy::manual_dangling_ptr)]
            let hicon = LoadIconW(Some(hinst.into()), PCWSTR(1 as *const u16)).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinst.into(),
                hIcon: hicon,
                hIconSm: hicon,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(class_w.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
    }

    pub fn create_egui_window(
        config: WindowConfig,
        content: Box<dyn EguiWindowContent>,
    ) -> Result<HWND, String> {
        ensure_class_registered();

        let dark = system_prefers_dark_mode();
        let ctx = egui::Context::default();
        let palette = configure_egui_context(&ctx, dark);

        let state = Box::new(RefCell::new(HostState {
            config: config.clone(),
            ctx,
            palette,
            renderer: SoftwareRenderer::new(),
            surface: None,
            events: Vec::new(),
            known_modifiers: None,
            start_time: Instant::now(),
            last_paint: None,
            repaint_soon: false,
            dpi: 96,
            current_cursor: egui::CursorIcon::Default,
            pending_high_surrogate: None,
            taskbar: None,
            content,
        }));

        let mut style = WS_OVERLAPPED | WS_CAPTION;
        if config.closable || config.minimizable || config.maximizable {
            style |= WS_SYSMENU;
        }
        if config.resizable {
            style |= WS_THICKFRAME;
        }
        if config.minimizable {
            style |= WS_MINIMIZEBOX;
        }
        if config.maximizable {
            style |= WS_MAXIMIZEBOX;
        }
        let ex_style = if config.always_on_top {
            WS_EX_TOPMOST
        } else {
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0)
        };

        let class_w = to_wide(WINDOW_CLASS_NAME);
        let title_w = to_wide(&config.title);
        let state_ptr = Box::into_raw(state);

        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let screen_h = GetSystemMetrics(SM_CYSCREEN);
            let x = ((screen_w - config.width) / 2).max(20);
            let y = ((screen_h - config.height) / 2).max(20);

            let hwnd = CreateWindowExW(
                ex_style,
                PCWSTR(class_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                style,
                x,
                y,
                config.width,
                config.height,
                None,
                None,
                Some(hinst.into()),
                Some(state_ptr as *const _),
            )
            .map_err(|e| {
                drop(Box::from_raw(state_ptr));
                format!("CreateWindowExW failed: {e}")
            })?;

            // Adjust outer size to match exact requested client DIP dimensions at actual monitor DPI.
            let dpi = GetDpiForWindow(hwnd).max(96);
            if let Ok(mut s) = (*state_ptr).try_borrow_mut() {
                s.dpi = dpi;
            }
            let ppp = dpi as f32 / 96.0;
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: (config.width as f32 * ppp) as i32,
                bottom: (config.height as f32 * ppp) as i32,
            };
            let _ = AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi);
            let win_w = rect.right - rect.left;
            let win_h = rect.bottom - rect.top;
            let cx = ((screen_w - win_w) / 2).max(20);
            let cy = ((screen_h - win_h) / 2).max(20);

            apply_dwm_dark_titlebar(hwnd, dark);

            let insert_after = if config.always_on_top {
                Some(HWND_TOPMOST)
            } else {
                None
            };
            let _ = SetWindowPos(
                hwnd,
                insert_after,
                cx,
                cy,
                win_w,
                win_h,
                if config.always_on_top {
                    windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0)
                } else {
                    SWP_NOZORDER
                },
            );

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
            Ok(hwnd)
        }
    }

    pub fn focus_existing_window(hwnd: HWND, always_on_top: bool) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            if always_on_top {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE,
                );
            }
            let _ = SetForegroundWindow(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    pub fn invalidate_window(hwnd: HWND) {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    pub fn destroy_egui_window(hwnd: HWND) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}
