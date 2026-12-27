use super::*;
use crate::platform::remote_input::{
    deliver_tracked, flush_held, MouseButton, RemoteEvent, RemoteHeld, RemoteTarget,
};
use std::cell::Cell;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    VIRTUAL_KEY,
};

static ELEVATED_LOGGED: Mutex<Option<Instant>> = Mutex::new(None);

fn log_elevated_drop() {
    let mut last = ELEVATED_LOGGED.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) {
        eprintln!(
            "Sill-win: remote control input dropped for elevated target window (Windows UIPI; Sill-win never elevates)."
        );
        *last = Some(Instant::now());
    }
}

fn send_raw(inputs: &[INPUT]) -> u32 {
    if inputs.is_empty() || console_state() != LockState::Unlocked {
        return 0;
    }
    unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) }
}

fn foreground_is_elevated() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        return false;
    }
    let root = unsafe { GetAncestor(fg, GA_ROOT) };
    let target = if root.is_invalid() { fg } else { root };
    owner(target).is_some_and(|(pid, _)| runs_elevated(pid))
}

fn cursor_point_is_elevated() -> bool {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return false;
    }
    let at = unsafe { WindowFromPoint(pt) };
    if at.is_invalid() {
        return false;
    }
    let root = unsafe { GetAncestor(at, GA_ROOT) };
    let target = if root.is_invalid() { at } else { root };
    owner(target).is_some_and(|(pid, _)| runs_elevated(pid))
}

pub(super) fn bring_to_front(window: &Window) -> bool {
    if console_state() != LockState::Unlocked
        || !window.available(true)
        || runs_elevated(window.binding.owner.0)
    {
        return false;
    }
    let h = window.handle();
    let _ = unsafe { SetForegroundWindow(h) };
    let fg = unsafe { GetForegroundWindow() };
    console_state() == LockState::Unlocked
        && window.available(true)
        && !fg.is_invalid()
        && unsafe { GetAncestor(fg, GA_ROOT) } == h
}

struct WindowsRemoteTarget<'a> {
    platform: &'a WindowsPlatform,
    target: Option<&'a CaptureTarget>,
    monitor_target: bool,
    last_virtual_point: Cell<Option<(i32, i32)>>,
}

impl WindowsRemoteTarget<'_> {
    fn target_window_elevated(&self, event: RemoteEvent) -> bool {
        if !self.monitor_target {
            return false;
        }
        match event {
            RemoteEvent::MoveAbs { .. } => false,
            RemoteEvent::MouseButton { down: false, .. }
            | RemoteEvent::Key { down: false, .. }
            | RemoteEvent::UnicodeUp(_) => false,
            RemoteEvent::MouseButton { down: true, .. } | RemoteEvent::Wheel { .. } => {
                if let Some((px, py)) = self.last_virtual_point.get() {
                    let at = unsafe { WindowFromPoint(POINT { x: px, y: py }) };
                    if !at.is_invalid() {
                        let root = unsafe { GetAncestor(at, GA_ROOT) };
                        let hwnd = if root.is_invalid() { at } else { root };
                        return owner(hwnd).is_some_and(|(pid, _)| runs_elevated(pid));
                    }
                }
                cursor_point_is_elevated()
            }
            RemoteEvent::Key { down: true, .. } | RemoteEvent::UnicodeDown(_) => {
                foreground_is_elevated()
            }
        }
    }
}

fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

impl RemoteTarget for WindowsRemoteTarget<'_> {
    fn allowed(&self, release_only: bool) -> bool {
        if console_state() != LockState::Unlocked {
            return false;
        }
        if release_only {
            return true;
        }
        match self.target {
            Some(CaptureTarget::Monitor(key)) => {
                self.platform.desktop && monitors::resolve(key).is_ok()
            }
            Some(CaptureTarget::Window(id)) => self.platform.window(*id).is_some_and(|window| {
                let h = window.handle();
                let fg = unsafe { GetForegroundWindow() };
                window.available(true)
                    && !runs_elevated(window.binding.owner.0)
                    && !fg.is_invalid()
                    && unsafe { GetAncestor(fg, GA_ROOT) } == h
            }),
            None => false,
        }
    }

    fn virtual_desktop(&self) -> Option<Rect> {
        unsafe {
            let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            (width > 0 && height > 0).then_some(Rect {
                left,
                top,
                width,
                height,
            })
        }
    }

    fn send(&self, event: RemoteEvent) -> bool {
        if self.target_window_elevated(event) {
            log_elevated_drop();
            return false;
        }
        match event {
            RemoteEvent::MoveAbs { dx, dy } => {
                let input = mouse_input(
                    dx,
                    dy,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                );
                let sent = send_raw(&[input]);
                if sent != 1 {
                    if foreground_is_elevated() {
                        log_elevated_drop();
                    }
                    return false;
                }
                true
            }
            RemoteEvent::MouseButton { button, down } => {
                let flag = match (button, down) {
                    (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
                    (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
                    (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
                    (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
                    (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
                };
                let input = mouse_input(0, 0, 0, flag);
                let sent = send_raw(&[input]);
                if sent != 1 {
                    if foreground_is_elevated() || cursor_point_is_elevated() {
                        log_elevated_drop();
                    }
                    return false;
                }
                true
            }
            RemoteEvent::Wheel {
                vertical,
                horizontal,
            } => {
                let mut batch = Vec::with_capacity(2);
                if vertical != 0 {
                    batch.push(mouse_input(0, 0, vertical as u32, MOUSEEVENTF_WHEEL));
                }
                if horizontal != 0 {
                    batch.push(mouse_input(0, 0, horizontal as u32, MOUSEEVENTF_HWHEEL));
                }
                if batch.is_empty() {
                    return true;
                }
                let sent = send_raw(&batch) as usize;
                if sent != batch.len() {
                    if foreground_is_elevated() || cursor_point_is_elevated() {
                        log_elevated_drop();
                    }
                    return false;
                }
                true
            }
            RemoteEvent::Key { vk, down, extended } => {
                let scan =
                    (unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } & 0xFF) as u16;
                let mut flags = KEYBD_EVENT_FLAGS(0);
                if extended {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                if !down {
                    flags |= KEYEVENTF_KEYUP;
                }
                let input = key_input(vk, scan, flags);
                let sent = send_raw(&[input]);
                if sent != 1 {
                    if foreground_is_elevated() {
                        log_elevated_drop();
                    }
                    return false;
                }
                true
            }
            RemoteEvent::UnicodeDown(unit) => {
                let input = key_input(0, unit, KEYEVENTF_UNICODE);
                let sent = send_raw(&[input]);
                if sent != 1 {
                    if foreground_is_elevated() {
                        log_elevated_drop();
                    }
                    return false;
                }
                true
            }
            RemoteEvent::UnicodeUp(unit) => {
                let input = key_input(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
                let sent = send_raw(&[input]);
                if sent != 1 {
                    if foreground_is_elevated() {
                        log_elevated_drop();
                    }
                    return false;
                }
                true
            }
        }
    }
}

pub(super) fn deliver_windows(
    platform: &WindowsPlatform,
    target: Option<&CaptureTarget>,
    actions: &[Action],
    held: &mut RemoteHeld,
    auth: &dyn Fn(bool) -> bool,
) -> bool {
    let last_point = actions.iter().rev().find_map(|a| match *a {
        Action::MoveTo { x, y } | Action::Zoom { x, y, .. } => Some((x, y)),
        _ => None,
    });
    let sink = WindowsRemoteTarget {
        platform,
        target,
        monitor_target: matches!(target, Some(CaptureTarget::Monitor(_))),
        last_virtual_point: Cell::new(last_point),
    };
    deliver_tracked(platform.remote_control, &sink, actions, held, auth)
}

pub(super) fn release_windows(platform: &WindowsPlatform, held: &mut RemoteHeld) -> bool {
    let sink = WindowsRemoteTarget {
        platform,
        target: None,
        monitor_target: false,
        last_virtual_point: Cell::new(None),
    };
    flush_held(platform.remote_control, &sink, held)
}
