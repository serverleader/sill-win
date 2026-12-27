use super::*;
use crate::platform::keyboard::KeyTarget;
use panespan_core::window_keys::{Layout, Posted};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, MapVirtualKeyExW, ToUnicodeEx, HKL, MAPVK_VK_TO_VSC, VK_SHIFT,
};

struct ThreadLayout(HKL);

impl Layout for ThreadLayout {
    fn character(&self, vk: u16, shift: bool) -> Option<u16> {
        let mut state = [0u8; 256];
        if shift {
            state[VK_SHIFT.0 as usize] = 0x80;
        }
        let scan = unsafe { MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_VSC, Some(self.0)) };
        let mut buffer = [0u16; 4];

        let count =
            unsafe { ToUnicodeEx(u32::from(vk), scan, &state, &mut buffer, 0x4, Some(self.0)) };
        (count == 1 && buffer[0] >= 0x20).then_some(buffer[0])
    }
}

pub(super) struct WindowKeys {
    window: Arc<Window>,
    tid: u32,
    layout: ThreadLayout,
}

impl WindowKeys {
    pub(super) fn new(window: Arc<Window>) -> Option<Self> {
        let (_, tid) = window.current_owner()?;
        let layout = ThreadLayout(unsafe { GetKeyboardLayout(tid) });
        Some(Self {
            window,
            tid,
            layout,
        })
    }

    fn post_raw(&self, to: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
        unsafe { PostMessageW(Some(to), msg, wparam, lparam) }.is_ok()
    }

    pub(super) fn zoom(&self, x: i16, y: i16, delta: i16) -> bool {
        let point = u32::from(x as u16) | (u32::from(y as u16) << 16);
        let wheel = (usize::from(delta as u16) << 16) | 0x0008;
        self.bound()
            && self.post_raw(
                self.handle(),
                WM_MOUSEWHEEL,
                WPARAM(wheel),
                LPARAM(point as i32 as isize),
            )
    }
    fn scan(&self, vk: u16) -> usize {
        (unsafe { MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_VSC, Some(self.layout.0)) } & 0xFF)
            as usize
    }
}

impl KeyTarget for WindowKeys {
    type Handle = HWND;

    fn bound(&self) -> bool {
        session_state(self.window.allow_rdp) == LockState::Unlocked
            && self.window.available(true)
            && self
                .window
                .current_owner()
                .is_some_and(|(_, tid)| tid == self.tid)
    }

    fn handle(&self) -> HWND {
        self.window.handle()
    }

    fn focus(&self) -> Option<(HWND, bool)> {
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetGUIThreadInfo(self.tid, &mut info) }.ok()?;
        let focused = info.hwndFocus;
        if focused.is_invalid() {
            return None;
        }
        let target = self.window.handle();
        let inside = focused == target || unsafe { IsChild(target, focused) }.as_bool();
        let same_thread = unsafe { GetWindowThreadProcessId(focused, None) } == self.tid;
        Some((focused, inside && same_thread))
    }

    fn layout(&self) -> &dyn Layout {
        &self.layout
    }

    fn post(&self, to: HWND, message: Posted) -> bool {
        let extended = |vk: u16| usize::from(matches!(vk, 0x21..=0x28 | 0x2D | 0x2E)) << 24;
        let (msg, wparam, lparam) = match message {
            Posted::KeyDown(vk) => (
                WM_KEYDOWN,
                usize::from(vk),
                1 | self.scan(vk) << 16 | extended(vk),
            ),
            Posted::KeyUp(vk) => (
                WM_KEYUP,
                usize::from(vk),
                1 | self.scan(vk) << 16 | extended(vk) | 1 << 30 | 1 << 31,
            ),
            Posted::Char(unit) => (WM_CHAR, usize::from(unit), 1),
        };
        self.post_raw(to, msg, WPARAM(wparam), LPARAM(lparam as isize))
    }
}
