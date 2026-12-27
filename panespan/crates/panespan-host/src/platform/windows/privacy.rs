use std::cell::{Cell, RefCell};
use windows::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::WindowsAndMessaging::*,
    },
};

#[link(name = "user32")]
extern "system" {
    fn LockWorkStation() -> i32;
}

pub(super) fn lock() {
    if unsafe { LockWorkStation() } == 0 {
        eprintln!(
            "Could not lock Windows: {}",
            std::io::Error::last_os_error()
        );
    }
}

struct Overlay {
    window: HWND,
    keyboard: HHOOK,
    mouse: HHOOK,
}
impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWindowsHookEx(self.keyboard);
            let _ = UnhookWindowsHookEx(self.mouse);
            let _ = DestroyWindow(self.window);
        }
    }
}
thread_local! {
    static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
    static INPUT: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "system" fn key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0
        && matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN)
        && ((*(l.0 as *const KBDLLHOOKSTRUCT)).flags.0 & LLKHF_INJECTED.0) == 0
    {
        INPUT.set(true);
    }
    CallNextHookEx(None, code, w, l)
}
unsafe extern "system" fn mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0
        && matches!(
            w.0 as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
        && ((*(l.0 as *const MSLLHOOKSTRUCT)).flags & LLMHF_INJECTED) == 0
    {
        INPUT.set(true);
    }
    CallNextHookEx(None, code, w, l)
}

unsafe fn show() -> windows::core::Result<Overlay> {
    let window = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        w!("STATIC"),
        w!(""),
        WS_POPUP | WINDOW_STYLE(4),
        GetSystemMetrics(SM_XVIRTUALSCREEN),
        GetSystemMetrics(SM_YVIRTUALSCREEN),
        GetSystemMetrics(SM_CXVIRTUALSCREEN),
        GetSystemMetrics(SM_CYVIRTUALSCREEN),
        None,
        None,
        None,
        None,
    )?;
    if let Err(e) = SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE) {
        let _ = DestroyWindow(window);
        return Err(e);
    }
    let keyboard = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(key), None, 0) {
        Ok(h) => h,
        Err(e) => {
            let _ = DestroyWindow(window);
            return Err(e);
        }
    };
    let mouse = match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), None, 0) {
        Ok(h) => h,
        Err(e) => {
            let _ = UnhookWindowsHookEx(keyboard);
            let _ = DestroyWindow(window);
            return Err(e);
        }
    };
    let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
    Ok(Overlay {
        window,
        keyboard,
        mouse,
    })
}

pub(super) fn darken(active: bool) -> Result<(), String> {
    OVERLAY.with_borrow_mut(|overlay| {
        if active && overlay.is_none() {
            INPUT.set(false);
            *overlay = Some(unsafe { show() }.map_err(|e| e.to_string())?);
        } else if !active {
            *overlay = None;
        }
        Ok(())
    })
}
pub(super) fn local_input() -> bool {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = DispatchMessageW(&msg);
        }
    }
    INPUT.replace(false)
}
