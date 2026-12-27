pub mod app_window;
mod apps;
mod audio;
mod clipboard;
mod cursor;
mod images;
pub mod owned;
mod pen;

mod remote_input;
mod video;
mod window_keys;

use super::capture_diag::{
    self, CaptureCause, CaptureFailure, CaptureStep, CaptureTargetKind, GuardLatch, HResultError,
    MonitorCheckFacts, SinkFacts, SinkStopReason, WindowCheckFacts,
};
use super::monitor_topology as monitors;
use super::{
    AppIcon, AppPermit, CaptureTarget, CatalogPermit, ClipboardPermit, ClipboardSnapshot,
    FitOutcome, FitRecord, FitTarget, MonitorCaptureFacts, MonitorStop, Platform, PointerSample,
    RestoreOutcome, SupportedWindowCommand, ThumbnailJob, VideoSink, VideoStream,
    WindowCommandOutcome, WindowCommandPermit,
};
use crate::platform::{
    apps_launch, evaluate_session_state, fit_target, order_monitor_stops, restore_target,
    retain_source_binding, SessionFacts, NO_ACTIVE_CONSOLE_SESSION,
};
use crate::window_admission::{logical_points, Binding};
use panespan_core::advert;
use panespan_core::frame_geometry::WindowPresence;
use panespan_core::hevc::AccessUnit;
use panespan_core::input::{Action, HitTest, Rect, WindowFacts};
use panespan_core::messages::{safe_label, AppInfo, CursorShape, LockState, WindowEntry};
use panespan_core::trust::{KeyProtector, StoreError};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONULL,
};
use windows::Win32::NetworkManagement::Dns::*;
use windows::Win32::NetworkManagement::IpHelper::{GetIpAddrTable, MIB_IPADDRTABLE};
use windows::Win32::Security::Cryptography::*;
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::{
    GetAwarenessFromDpiAwarenessContext, GetDpiForMonitor, GetThreadDpiAwarenessContext,
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    DPI_AWARENESS_PER_MONITOR_AWARE, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn clipboard_effects_allowed(allow_rdp: bool) -> bool {
    session_state(allow_rdp) == LockState::Unlocked
}

pub struct Dpapi;

fn dpapi(input: &[u8], seal: bool) -> Result<Vec<u8>, StoreError> {
    let blob = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let result = if seal {
            CryptProtectData(
                &blob,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &blob,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        result.map_err(|e| StoreError(format!("DPAPI: {e}")))?;
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        Ok(bytes)
    }
}

impl KeyProtector for Dpapi {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, StoreError> {
        dpapi(plain, true)
    }
    fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>, StoreError> {
        dpapi(sealed, false)
    }
}

fn window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn process_image_path(pid: u32) -> Option<String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(p);
        ok.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        (!path.is_empty()).then_some(path)
    }
}

fn process_name(pid: u32) -> String {
    process_image_path(pid)
        .and_then(|path| path.rsplit('\\').next().map(str::to_string))
        .unwrap_or_default()
}

fn cloaked(hwnd: HWND) -> bool {
    let mut value = 0u32;
    let got =
        unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut value as *mut _ as *mut _, 4) };
    got.is_err() || value != 0
}

fn streamable(hwnd: HWND) -> bool {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        IsWindowVisible(hwnd).as_bool()
            && GetAncestor(hwnd, GA_ROOT) == hwnd
            && ex & WS_EX_TOOLWINDOW.0 == 0
            && !cloaked(hwnd)
            && GetWindowTextLengthW(hwnd) > 0
    }
}

unsafe extern "system" fn collect(hwnd: HWND, param: LPARAM) -> BOOL {
    let list = unsafe { &mut *(param.0 as *mut Vec<HWND>) };
    if streamable(hwnd) {
        list.push(hwnd);
    }
    TRUE
}

fn top_level() -> Result<Vec<HWND>, String> {
    let mut list = Vec::new();

    unsafe { EnumWindows(Some(collect), LPARAM(&mut list as *mut _ as isize)) }
        .map_err(|e| format!("cannot enumerate top-level windows: {e}"))?;
    Ok(list)
}

pub fn print_windows() {
    let list = match top_level() {
        Ok(list) => list,
        Err(e) => {
            eprintln!("{e}");
            return;
        }
    };
    for h in list {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        println!(
            "{:#x}  {}  {}",
            h.0 as usize,
            process_name(pid),
            safe_label(&window_text(h), 80)
        );
    }
}

fn rect_from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Option<Rect> {
    Some(Rect {
        left,
        top,
        width: right.checked_sub(left).filter(|width| *width > 0)?,
        height: bottom.checked_sub(top).filter(|height| *height > 0)?,
    })
}

fn frame_rect(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut _ as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    rect_from_edges(r.left, r.top, r.right, r.bottom)
}

fn runs_elevated(pid: u32) -> bool {
    unsafe {
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return true;
        };
        let mut token = HANDLE::default();
        let opened =
            windows::Win32::System::Threading::OpenProcessToken(p, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(p);
        if opened.is_err() {
            return true;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0;
        let got = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut e as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        got.is_err() || e.TokenIsElevated != 0
    }
}

fn self_elevated() -> bool {
    runs_elevated(unsafe { GetCurrentProcessId() })
}

pub fn is_off_console() -> bool {
    unsafe {
        let mut session = 0;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session).is_ok()
            && WTSGetActiveConsoleSessionId() != session
    }
}

pub fn session_state(allow_rdp: bool) -> LockState {
    const WTS_SESSIONSTATE_UNLOCK: u32 = 1;
    unsafe {
        let mut session = 0u32;
        let session_id = ProcessIdToSessionId(GetCurrentProcessId(), &mut session)
            .ok()
            .map(|()| session);
        let active_console_session_id = WTSGetActiveConsoleSessionId();
        let Some(sid) = session_id else {
            return LockState::Locked;
        };
        let on_console = active_console_session_id != NO_ACTIVE_CONSOLE_SESSION
            && active_console_session_id == sid;
        if !allow_rdp && !on_console {
            return LockState::OffConsole;
        }
        if sid == 0 {
            return LockState::Locked;
        }

        let mut info = PWSTR::null();
        let mut bytes = 0u32;
        let (session_active, session_unlocked) =
            if WTSQuerySessionInformationW(None, sid, WTSSessionInfoEx, &mut info, &mut bytes)
                .is_ok()
                && !info.is_null()
            {
                let parsed = if (bytes as usize) >= std::mem::size_of::<WTSINFOEXW>() {
                    let ex = &*(info.0 as *const WTSINFOEXW);
                    if ex.Level == 1 {
                        let level1 = &ex.Data.WTSInfoExLevel1;
                        (
                            Some(level1.SessionState == WTSActive),
                            Some(level1.SessionFlags as u32 == WTS_SESSIONSTATE_UNLOCK),
                        )
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                };
                WTSFreeMemory(info.0 as *mut _);
                parsed
            } else {
                if !info.is_null() {
                    WTSFreeMemory(info.0 as *mut _);
                }
                (None, None)
            };

        let protocol_type = if allow_rdp && !on_console {
            let mut proto = PWSTR::null();
            let mut proto_bytes = 0u32;
            let got = if WTSQuerySessionInformationW(
                None,
                sid,
                WTSClientProtocolType,
                &mut proto,
                &mut proto_bytes,
            )
            .is_ok()
                && !proto.is_null()
            {
                let value = ((proto_bytes as usize) >= std::mem::size_of::<u16>())
                    .then(|| std::ptr::read_unaligned(proto.0 as *const u16));
                WTSFreeMemory(proto.0 as *mut _);
                value
            } else {
                if !proto.is_null() {
                    WTSFreeMemory(proto.0 as *mut _);
                }
                None
            };
            got
        } else {
            None
        };

        let default_input_desktop = if let Ok(desk) = OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS.0),
        ) {
            let mut name = [0u16; 64];
            let mut needed = 0;
            let read = GetUserObjectInformationW(
                HANDLE(desk.0),
                UOI_NAME,
                Some(name.as_mut_ptr() as *mut _),
                std::mem::size_of_val(&name) as u32,
                Some(&mut needed),
            );
            let _ = CloseDesktop(desk);
            let text =
                String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap_or(0)]);
            read.is_ok() && text.eq_ignore_ascii_case("Default")
        } else {
            false
        };

        evaluate_session_state(
            SessionFacts {
                session_id: Some(sid),
                active_console_session_id,
                session_active,
                session_unlocked,
                protocol_type,
                default_input_desktop,
            },
            allow_rdp,
        )
    }
}

pub fn console_state() -> LockState {
    session_state(false)
}

fn window_points_dpi(h: HWND) -> Option<u32> {
    let (mut dpi_x, mut dpi_y) = (0, 0);
    unsafe {
        let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONULL);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).ok()?;
    }
    panespan_core::frame_geometry::points_dpi(Some((dpi_x, dpi_y)))
}

fn owner(hwnd: HWND) -> Option<(u32, u32)> {
    let mut pid = 0;
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (tid != 0 && pid != 0).then_some((pid, tid))
}

fn window_aumid(hwnd: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let mut value = store.GetValue(&apps::APP_USER_MODEL_ID).ok()?;
        let text = PropVariantToStringAlloc(&value).ok();
        let _ = PropVariantClear(&mut value);
        let text = text?;
        let result = text.to_string().ok().filter(|value| !value.is_empty());
        CoTaskMemFree(Some(text.0.cast()));
        result
    }
}

struct Window {
    binding: Binding,
    marker: Arc<[u16]>,
    app: String,
    bundle_id: String,
    explicit: bool,
    pub(super) allow_rdp: bool,
}

impl Window {
    fn handle(&self) -> HWND {
        HWND(self.binding.hwnd as *mut _)
    }

    fn marked(&self) -> bool {
        unsafe {
            GetPropW(self.handle(), PCWSTR(self.marker.as_ptr())).0 as usize
                == self.binding.id as usize
        }
    }

    fn current_owner(&self) -> Option<(u32, u32)> {
        let current = owner(self.handle())?;
        self.marked().then_some(current)
    }

    fn shown(&self) -> bool {
        let h = self.handle();
        !unsafe { IsIconic(h) }.as_bool() && streamable(h)
    }

    fn available(&self, unlocked: bool) -> bool {
        self.binding
            .available(self.current_owner(), self.shown(), unlocked)
    }

    fn presence(&self) -> WindowPresence {
        let h = self.handle();
        if !self.binding.matches(self.current_owner()) {
            return WindowPresence::Gone;
        }
        let iconic = unsafe { IsIconic(h) }.as_bool();
        if !streamable(h) {
            WindowPresence::Gone
        } else if iconic {
            WindowPresence::Minimized
        } else {
            WindowPresence::Shown
        }
    }

    fn check_facts(&self, sink: SinkFacts, allow_minimized: bool) -> WindowCheckFacts {
        let h = self.handle();
        let ex = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
        WindowCheckFacts {
            sink,
            window_id: self.binding.id,
            expected_owner: self.binding.owner,
            current_owner: owner(h),
            marked: self.marked(),
            visible: unsafe { IsWindowVisible(h) }.as_bool(),
            is_root: unsafe { GetAncestor(h, GA_ROOT) } == h,
            tool_window: ex & WS_EX_TOOLWINDOW.0 != 0,
            cloaked: cloaked(h),
            has_title: unsafe { GetWindowTextLengthW(h) } > 0,
            iconic: unsafe { IsIconic(h) }.as_bool(),
            allow_minimized,
        }
    }

    fn entry(&self) -> Option<WindowEntry> {
        if !self.available(true) {
            return None;
        }
        let h = self.handle();
        let r = frame_rect(h)?;

        let dpi = window_points_dpi(h)?;
        let entry = WindowEntry {
            id: self.binding.id,
            title: safe_label(&window_text(h), 120),
            app_name: self.app.trim_end_matches(".exe").to_string(),
            bundle_id: self.bundle_id.clone(),
            width: logical_points(r.width, dpi)?,
            height: logical_points(r.height, dpi)?,
        };
        self.available(true).then_some(entry)
    }

    fn admit(
        index: usize,
        raw: isize,
        marker: Arc<[u16]>,
        allow_rdp: bool,
    ) -> Result<Self, String> {
        let h = HWND(raw as *mut _);
        let owner = owner(h).ok_or("invalid --hwnd")?;
        let app = process_name(owner.0);
        Self::admit_bound(
            Binding::new(index, raw, owner)?,
            marker,
            app.clone(),
            app.to_lowercase(),
            true,
            allow_rdp,
        )
    }

    fn admit_dynamic(
        id: u32,
        raw: isize,
        marker: Arc<[u16]>,
        app: String,
        bundle_id: String,
        allow_rdp: bool,
    ) -> Result<Self, String> {
        let h = HWND(raw as *mut _);
        let owner = owner(h).ok_or("invalid --hwnd")?;
        Self::admit_bound(
            Binding::with_id(id, raw, owner)?,
            marker,
            app,
            bundle_id,
            false,
            allow_rdp,
        )
    }

    fn admit_bound(
        binding: Binding,
        marker: Arc<[u16]>,
        app: String,
        bundle_id: String,
        explicit: bool,
        allow_rdp: bool,
    ) -> Result<Self, String> {
        let h = HWND(binding.hwnd as *mut _);
        let owner = binding.owner;
        if !streamable(h) {
            return Err("that handle is not a visible top-level window".into());
        }
        if runs_elevated(owner.0) {
            return Err("that window runs as administrator or its owner cannot be verified".into());
        }

        unsafe {
            if !GetPropW(h, PCWSTR(marker.as_ptr())).0.is_null() {
                return Err("duplicate --hwnd for the same window".into());
            }
            SetPropW(
                h,
                PCWSTR(marker.as_ptr()),
                Some(HANDLE(binding.id as usize as *mut _)),
            )
            .map_err(|e| format!("cannot bind --hwnd to this window lifetime: {e}"))?;
        }
        let window = Self {
            binding,
            marker,
            app,
            bundle_id,
            explicit,
            allow_rdp,
        };
        if !window.binding.matches(window.current_owner()) || !streamable(h) {
            return Err("window changed during admission".into());
        }
        Ok(window)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if self.marked() {
            unsafe {
                let _ = RemovePropW(self.handle(), PCWSTR(self.marker.as_ptr()));
            }
        }
    }
}

pub struct WindowsPlatform {
    windows: Mutex<Vec<Arc<Window>>>,
    next_id: AtomicU32,
    marker: Arc<[u16]>,
    host: String,
    pub clipboard_images: bool,
    clipboard: Option<clipboard::ClipboardBackend>,
    apps: Option<apps::AppsBackend>,
    desktop: bool,

    keyboard: bool,

    remote_control: bool,

    allow_rdp: bool,
    pen: pen::Sink,
}

impl WindowsPlatform {
    pub fn from_title(title: &str, display_name: Option<&str>) -> Result<Self, String> {
        Self::from_title_with_clipboard(title, display_name, false)
    }

    pub fn from_title_with_clipboard(
        title: &str,
        display_name: Option<&str>,
        enable_clipboard: bool,
    ) -> Result<Self, String> {
        Self::from_title_with_features(title, display_name, enable_clipboard, false, false, false)
    }

    pub fn from_title_with_features(
        title: &str,
        display_name: Option<&str>,
        enable_clipboard: bool,
        enable_apps: bool,
        enable_desktop: bool,
        allow_rdp: bool,
    ) -> Result<Self, String> {
        let needle = title.to_lowercase();
        if needle.trim().is_empty() {
            return Err("empty --title".into());
        }
        let found: Vec<_> = top_level()?
            .into_iter()
            .filter(|h| window_text(*h).to_lowercase().contains(&needle))
            .collect();
        let h = match found.as_slice() {
            [one] => *one,
            [] => return Err(format!("no window title contains {title:?}")),
            many => {
                return Err(format!(
                    "{} windows match {title:?}; choose --hwnd",
                    many.len()
                ))
            }
        };
        let platform = Self::new_with_features(
            &[h.0 as isize],
            display_name,
            enable_clipboard,
            enable_apps,
            enable_desktop,
            allow_rdp,
        )?;
        let window = platform.window(1).ok_or("window admission failed")?;
        if !window_text(h).to_lowercase().contains(&needle)
            || !window.binding.matches(window.current_owner())
        {
            return Err("window changed during title admission".into());
        }
        Ok(platform)
    }

    pub fn new(hwnds: &[isize], display_name: Option<&str>) -> Result<Self, String> {
        Self::new_with_clipboard(hwnds, display_name, false)
    }

    pub fn new_with_clipboard(
        hwnds: &[isize],
        display_name: Option<&str>,
        enable_clipboard: bool,
    ) -> Result<Self, String> {
        Self::new_with_features(hwnds, display_name, enable_clipboard, false, false, false)
    }

    pub fn new_with_features(
        hwnds: &[isize],
        display_name: Option<&str>,
        enable_clipboard: bool,
        enable_apps: bool,
        enable_desktop: bool,
        allow_rdp: bool,
    ) -> Result<Self, String> {
        if hwnds.is_empty() && !(enable_apps || enable_desktop) {
            return Err("choose explicit --hwnd values, one --title, --apps, or --desktop".into());
        }
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext())
                != DPI_AWARENESS_PER_MONITOR_AWARE
            {
                return Err("per-monitor DPI awareness is required".into());
            }
        }
        if self_elevated() {
            return Err("run Sill-win as a normal user, not as administrator".into());
        }
        let nonce: [u8; 16] = ring::rand::generate(&ring::rand::SystemRandom::new())
            .map_err(|_| "cannot generate window lifetime marker")?
            .expose();
        let marker: Arc<[u16]> = wide(&format!(
            "PaneSpan.{}",
            panespan_core::identity::b64url(&nonce)
        ))
        .into();
        let apps = enable_apps
            .then(|| apps::AppsBackend::new(allow_rdp))
            .transpose()?;
        let mut windows = Vec::with_capacity(hwnds.len());
        for (index, &raw) in hwnds.iter().enumerate() {
            if raw == 0 || hwnds[..index].contains(&raw) {
                return Err("invalid or duplicate --hwnd".into());
            }
            let mut window = Window::admit(index, raw, marker.clone(), allow_rdp)?;
            if let Some(backend) = &apps {
                let win_aumid = window_aumid(window.handle());
                let win_exe = process_image_path(window.binding.owner.0);
                if let Some(record) = backend.records().iter().find(|record| {
                    apps_launch::candidate_matches_record(
                        win_aumid.as_deref(),
                        win_exe.as_deref(),
                        &record.match_key,
                        record.expected_exe.as_deref(),
                    )
                    .is_some()
                }) {
                    window.app = record.info.name.clone();
                    window.bundle_id = record.info.bundle_id.clone();
                }
            }
            windows.push(Arc::new(window));
        }
        let host = display_name.map(str::to_string).unwrap_or_else(|| {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            unsafe {
                GetComputerNameExW(
                    ComputerNameDnsHostname,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut len,
                )
            }
            .map(|_| String::from_utf16_lossy(&name[..len as usize]))
            .unwrap_or_else(|_| "PC".into())
        });
        Ok(WindowsPlatform {
            windows: Mutex::new(windows),
            next_id: AtomicU32::new(
                u32::try_from(hwnds.len())
                    .ok()
                    .and_then(|value| value.checked_add(1))
                    .ok_or("too many windows")?,
            ),
            marker,
            host,
            clipboard_images: false,
            clipboard: enable_clipboard
                .then(|| clipboard::ClipboardBackend::new(nonce, allow_rdp))
                .transpose()?,
            apps,
            desktop: enable_desktop,
            keyboard: false,
            remote_control: false,
            allow_rdp,
            pen: Default::default(),
        })
    }

    fn prune_dynamic(&self) {
        self.windows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|window| {
                retain_source_binding(
                    window.explicit,
                    window.binding.matches(window.current_owner()),
                )
            });
    }

    fn window(&self, id: u32) -> Option<Arc<Window>> {
        self.prune_dynamic();
        self.windows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|window| window.binding.id == id)
            .cloned()
    }

    pub fn enable_keyboard(&mut self) {
        self.keyboard = true;
    }

    pub fn enable_remote_control(&mut self) {
        self.remote_control = true;
    }
}

struct WindowHit(Option<Arc<Window>>);

impl HitTest for WindowHit {
    fn target_at(&self, x: i32, y: i32) -> bool {
        let Some(w) = &self.0 else {
            return false;
        };
        if !w.available(session_state(w.allow_rdp) == LockState::Unlocked) {
            return false;
        }
        let at = unsafe { WindowFromPoint(POINT { x, y }) };
        !at.is_invalid()
            && unsafe { GetAncestor(at, GA_ROOT) } == w.handle()
            && w.binding.matches(w.current_owner())
    }
}

enum CaptureGuard {
    Window(Arc<Window>),
    Monitor(MonitorGuard),
}

struct MonitorGuard {
    expected: MonitorCaptureFacts,
}

struct GuardedSink {
    guard: CaptureGuard,
    sink: Arc<dyn VideoSink>,
    latch: GuardLatch,
    allow_rdp: bool,

    revoked: std::sync::OnceLock<Arc<AtomicBool>>,
}

struct ThumbnailGuard {
    window: Arc<Window>,
    permit: CatalogPermit,
    stop: Arc<AtomicBool>,
}

impl ThumbnailGuard {
    fn allowed(&self) -> bool {
        !self.stop.load(Ordering::SeqCst)
            && self.permit.allowed()
            && session_state(self.window.allow_rdp) == LockState::Unlocked
            && self.window.available(true)
            && !runs_elevated(self.window.binding.owner.0)
    }
}

struct WindowsThumbnailJob {
    permit: CatalogPermit,
    stop: Arc<AtomicBool>,
    result: Option<mpsc::Receiver<Result<Option<Vec<u8>>, String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl WindowsThumbnailJob {
    fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl ThumbnailJob for WindowsThumbnailJob {
    fn try_result(&mut self) -> Option<Result<Option<Vec<u8>>, String>> {
        let result = match self.result.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err("thumbnail worker disconnected".into()),
        };
        self.result = None;
        self.join();
        Some(result)
    }

    fn cancel(&mut self) {
        self.permit.cancel();
        self.stop.store(true, Ordering::SeqCst);
        self.join();
        self.result = None;
    }
}

impl Drop for WindowsThumbnailJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl GuardedSink {
    fn monitor_facts(binding: &monitors::MonitorBinding) -> MonitorCaptureFacts {
        MonitorCaptureFacts {
            key: binding.key.clone(),
            hmonitor: binding.hmonitor,
            effective_dpi: binding.effective_dpi,
            left: binding.bounds.left,
            top: binding.bounds.top,
            right: binding.bounds.right,
            bottom: binding.bounds.bottom,
            primary: binding.primary,
        }
    }

    fn target_kind(&self) -> CaptureTargetKind {
        match &self.guard {
            CaptureGuard::Window(window) => CaptureTargetKind::Window(window.binding.id),
            CaptureGuard::Monitor(_) => CaptureTargetKind::Monitor,
        }
    }

    fn sink_facts(&self, control_stop: bool) -> SinkFacts {
        let inner_sink_finished = self.sink.is_finished();
        let inner_sink_allowed = self.sink.allowed();

        let inner_sink_retired = self.sink.retirement().is_some();
        SinkFacts {
            control_stop,
            guard_stopped: self.latch.is_stopped(),
            guard_revoked: self.revoked(),
            inner_sink_finished,
            inner_sink_allowed,
            inner_sink_retired,
            lock_state: session_state(self.allow_rdp),
        }
    }

    fn inner_stop_reason(&self) -> Option<SinkStopReason> {
        self.sink.stop_reason()
    }

    fn is_stopped(&self) -> bool {
        self.latch.is_stopped()
    }

    fn saved_failure(&self) -> Option<CaptureFailure> {
        self.latch.saved_failure()
    }

    fn latch_failure(&self, failure: CaptureFailure) -> CaptureFailure {
        self.latch.latch_failure(failure)
    }

    fn check_latched(&self) -> Result<(), CaptureFailure> {
        self.latch.check_latched()
    }

    fn take_failure(&self) -> Option<CaptureFailure> {
        self.latch.take_failure()
    }

    fn check_target_inner(
        &self,
        step: CaptureStep,
        item_size: Option<Result<(i32, i32), HResultError>>,
        control_stop: bool,
    ) -> Result<(), CaptureFailure> {
        let target = self.target_kind();
        let sink_before = self.sink_facts(control_stop);
        capture_diag::check_sink(&sink_before)
            .map_err(|cause| CaptureFailure::new(target, step, cause))?;
        match &self.guard {
            CaptureGuard::Window(window) => {
                if let Some(Err(hr)) = item_size {
                    return Err(CaptureFailure::new(
                        target,
                        step,
                        CaptureCause::ItemSizeError(hr),
                    ));
                }
                let facts = window.check_facts(sink_before, true);
                capture_diag::check_window(&facts)
                    .map_err(|cause| CaptureFailure::new(target, step, cause))?;
                let sink_after = self.sink_facts(control_stop);
                capture_diag::check_sink(&sink_after)
                    .map_err(|cause| CaptureFailure::new(target, step, cause))
            }
            CaptureGuard::Monitor(monitor) => {
                if let Some(Err(hr)) = item_size {
                    return Err(CaptureFailure::new(
                        target,
                        step,
                        CaptureCause::ItemSizeError(hr),
                    ));
                }
                let resolve = monitors::resolve(&monitor.expected.key)
                    .map(|current| Self::monitor_facts(&current));
                let sink_after = self.sink_facts(control_stop);
                let facts = MonitorCheckFacts {
                    sink: sink_after,
                    desktop_enabled: true,
                    expected: monitor.expected.clone(),
                    resolve,
                    item_size,
                };
                capture_diag::check_monitor(&facts)
                    .map_err(|cause| CaptureFailure::new(target, step, cause))
            }
        }
    }

    fn check_target(
        &self,
        step: CaptureStep,
        item_size: Option<Result<(i32, i32), HResultError>>,
        control_stop: bool,
    ) -> Result<(), CaptureFailure> {
        self.latch
            .check_step(|| self.check_target_inner(step, item_size, control_stop))
    }

    fn revoke_with(&self, cancel: Arc<AtomicBool>) {
        let _ = self.revoked.set(cancel);
    }

    fn revoked(&self) -> bool {
        self.revoked
            .get()
            .is_some_and(|cancel| cancel.load(Ordering::SeqCst))
    }

    fn capture_dpi(&self) -> u32 {
        match &self.guard {
            CaptureGuard::Window(window) => window_points_dpi(window.handle()).unwrap_or(0),
            CaptureGuard::Monitor(monitor) => monitor.expected.effective_dpi.0,
        }
    }

    fn allowed(&self) -> bool {
        let revoked = self.revoked();
        let sink_ended = revoked || self.sink.is_finished() || !self.sink.allowed();
        self.latch.allow_delivery(
            || self.check_target_inner(CaptureStep::FrameDelivery, None, false),
            || self.finished(),
            || {
                if !revoked {
                    self.latch.mark_stopped();
                }
            },
            sink_ended,
        )
    }

    fn presence(&self) -> WindowPresence {
        if !self.allowed() {
            return WindowPresence::Gone;
        }
        match &self.guard {
            CaptureGuard::Window(window) => window.presence(),
            CaptureGuard::Monitor(_) => WindowPresence::Shown,
        }
    }

    fn window_handle(&self) -> Option<HWND> {
        match &self.guard {
            CaptureGuard::Window(window) => Some(window.handle()),
            CaptureGuard::Monitor(_) => None,
        }
    }

    fn check_monitor_binding(
        &self,
        step: CaptureStep,
        control_stop: bool,
    ) -> Result<monitors::MonitorBinding, CaptureFailure> {
        self.latch.check_step(|| {
            let CaptureGuard::Monitor(monitor) = &self.guard else {
                return Err(CaptureFailure::new(
                    self.target_kind(),
                    step,
                    CaptureCause::WrongTargetKind,
                ));
            };
            let sink_before = self.sink_facts(control_stop);
            capture_diag::check_sink(&sink_before)
                .map_err(|cause| CaptureFailure::new(CaptureTargetKind::Monitor, step, cause))?;
            let resolved = monitors::resolve(&monitor.expected.key);
            let sink_after = self.sink_facts(control_stop);
            let facts = MonitorCheckFacts {
                sink: sink_after,
                desktop_enabled: true,
                expected: monitor.expected.clone(),
                resolve: resolved
                    .as_ref()
                    .map(Self::monitor_facts)
                    .map_err(Clone::clone),
                item_size: None,
            };
            capture_diag::check_monitor(&facts)
                .map_err(|cause| CaptureFailure::new(CaptureTargetKind::Monitor, step, cause))?;
            Ok(resolved.expect("check_monitor succeeded only for Ok(binding)"))
        })
    }

    fn is_monitor(&self) -> bool {
        matches!(&self.guard, CaptureGuard::Monitor(_))
    }

    fn check_monitor_size(
        &self,
        step: CaptureStep,
        item_size: Result<(i32, i32), HResultError>,
        control_stop: bool,
    ) -> Result<(), CaptureFailure> {
        let size_arg = if self.is_monitor() {
            Some(item_size)
        } else {
            item_size.err().map(Err)
        };
        if let Err(failure) = self.check_target(step, size_arg, control_stop) {
            self.finished();
            return Err(failure);
        }
        Ok(())
    }
}

impl Drop for GuardedSink {
    fn drop(&mut self) {
        self.finished();
    }
}

impl VideoSink for GuardedSink {
    fn allowed(&self) -> bool {
        GuardedSink::allowed(self)
    }

    fn finished(&self) {
        if self.latch.mark_stopped() {
            self.sink.finished();
        }
    }

    fn frame(&self, unit: AccessUnit, blank: bool) {
        if self.allowed() {
            self.sink.frame(unit, blank);
        }
    }

    fn is_finished(&self) -> bool {
        self.latch.is_stopped() || self.revoked() || self.sink.is_finished()
    }

    fn stop_reason(&self) -> Option<SinkStopReason> {
        self.sink.stop_reason()
    }
}

struct WindowFit(Arc<Window>);

const FIT_SETTLE: Duration = Duration::from_millis(250);

const FIT_ANSWER_MS: u32 = 250;

fn rect_of(r: RECT) -> Option<Rect> {
    rect_from_edges(r.left, r.top, r.right, r.bottom)
}

fn edges_of(r: Rect) -> RECT {
    RECT {
        left: r.left,
        top: r.top,
        right: r.left.saturating_add(r.width),
        bottom: r.top.saturating_add(r.height),
    }
}

fn monitor_rects(around: RECT) -> Option<(RECT, RECT)> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromRect(&around, MONITOR_DEFAULTTONULL);
        GetMonitorInfoW(monitor, &mut info).as_bool()
    }
    .then_some((info.rcMonitor, info.rcWork))
}

impl WindowFit {
    fn iconic(&self) -> bool {
        unsafe { IsIconic(self.0.handle()) }.as_bool()
    }

    fn placement(&self) -> Option<WINDOWPLACEMENT> {
        let mut placement = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        unsafe { GetWindowPlacement(self.0.handle(), &mut placement) }
            .ok()
            .map(|()| placement)
    }

    fn workspace_offset(around: RECT) -> (i32, i32) {
        monitor_rects(around).map_or((0, 0), |(all, work)| {
            (work.left - all.left, work.top - all.top)
        })
    }
}

impl FitTarget for WindowFit {
    fn bound(&self) -> bool {
        session_state(self.0.allow_rdp) == LockState::Unlocked
            && self.0.available(true)
            && !runs_elevated(self.0.binding.owner.0)
    }

    fn same_window(&self) -> bool {
        self.0.binding.matches(self.0.current_owner())
    }

    fn answering(&self) -> bool {
        unsafe {
            SendMessageTimeoutW(
                self.0.handle(),
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT | SMTO_BLOCK,
                FIT_ANSWER_MS,
                None,
            )
        }
        .0 != 0
    }

    fn frame(&self) -> Option<Rect> {
        if self.iconic() {
            let normal = self.placement()?.rcNormalPosition;
            let (x, y) = Self::workspace_offset(normal);
            return rect_from_edges(
                normal.left.checked_add(x)?,
                normal.top.checked_add(y)?,
                normal.right.checked_add(x)?,
                normal.bottom.checked_add(y)?,
            );
        }
        let mut r = RECT::default();
        unsafe { GetWindowRect(self.0.handle(), &mut r) }.ok()?;
        rect_of(r)
    }

    fn content(&self) -> Option<(i32, i32)> {
        frame_rect(self.0.handle()).map(|r| (r.width, r.height))
    }

    fn dpi(&self) -> Option<u32> {
        window_points_dpi(self.0.handle())
    }

    fn full_screen(&self) -> bool {
        let h = self.0.handle();
        if self.iconic() {
            return self
                .placement()
                .is_some_and(|p| p.flags.contains(WPF_RESTORETOMAXIMIZED));
        }
        if unsafe { IsZoomed(h) }.as_bool() {
            return true;
        }
        let Some(frame) = frame_rect(h).map(edges_of) else {
            return false;
        };
        monitor_rects(frame).is_some_and(|(all, _)| {
            frame.left <= all.left
                && frame.top <= all.top
                && frame.right >= all.right
                && frame.bottom >= all.bottom
        })
    }

    fn area(&self, around: Rect) -> Option<Rect> {
        let around = edges_of(around);
        let (_, mut work) = monitor_rects(around)?;

        if let Some(visible) = (!self.iconic())
            .then(|| frame_rect(self.0.handle()))
            .flatten()
            .map(edges_of)
        {
            work.left -= (visible.left - around.left).max(0);
            work.top -= (visible.top - around.top).max(0);
            work.right += (around.right - visible.right).max(0);
            work.bottom += (around.bottom - visible.bottom).max(0);
        }
        rect_of(work)
    }

    fn put(&self, to: Rect) -> bool {
        let h = self.0.handle();

        if unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32 & WS_THICKFRAME.0 == 0 {
            return false;
        }
        if self.iconic() {
            let Some(mut placement) = self.placement() else {
                return false;
            };
            let edges = edges_of(to);
            let (x, y) = Self::workspace_offset(edges);
            placement.rcNormalPosition = RECT {
                left: edges.left.saturating_sub(x),
                top: edges.top.saturating_sub(y),
                right: edges.right.saturating_sub(x),
                bottom: edges.bottom.saturating_sub(y),
            };
            placement.showCmd = SW_SHOWMINNOACTIVE.0 as u32;
            placement.flags = WPF_ASYNCWINDOWPLACEMENT;
            return self.same_window() && unsafe { SetWindowPlacement(h, &placement) }.is_ok();
        }

        if !self.same_window()
            || unsafe {
                SetWindowPos(
                    h,
                    None,
                    to.left,
                    to.top,
                    to.width,
                    to.height,
                    SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                )
            }
            .is_err()
        {
            return false;
        }
        let deadline = Instant::now() + FIT_SETTLE;
        while self.frame() != Some(to) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }
}

mod privacy;
impl Platform for WindowsPlatform {
    fn lock_workstation(&self) {
        privacy::lock()
    }
    fn set_privacy_darken(&self, active: bool) -> Result<(), String> {
        privacy::darken(active)
    }
    fn privacy_local_input(&self) -> bool {
        privacy::local_input()
    }
    fn supports_stream_settings(&self) -> bool {
        true
    }
    fn host_name(&self) -> String {
        self.host.clone()
    }

    fn desktop_available(&self) -> bool {
        self.desktop
    }

    fn supports_control(&self) -> bool {
        self.keyboard || self.remote_control
    }

    fn keyboard_available(&self) -> bool {
        self.keyboard
    }

    fn supports_remote_control(&self) -> bool {
        self.remote_control
    }

    fn remote_control_available(&self) -> bool {
        self.remote_control
    }

    fn monitor_bounds(&self, key: &str) -> Option<Rect> {
        if !self.desktop || session_state(self.allow_rdp) != LockState::Unlocked {
            return None;
        }
        let binding = monitors::resolve(key).ok()?;
        rect_from_edges(
            binding.bounds.left,
            binding.bounds.top,
            binding.bounds.right,
            binding.bounds.bottom,
        )
    }

    fn focus_window_for_remote(&self, window_id: u32) -> bool {
        if !self.remote_control {
            return false;
        }
        self.window(window_id)
            .is_some_and(|window| remote_input::bring_to_front(&window))
    }

    fn inject_remote(
        &self,
        target: Option<&CaptureTarget>,
        actions: &[Action],
        held: &mut crate::platform::remote_input::RemoteHeld,
        auth: &dyn Fn(bool) -> bool,
    ) -> bool {
        if !self.remote_control {
            return false;
        }
        remote_input::deliver_windows(self, target, actions, held, auth)
    }

    fn release_remote(&self, held: &mut crate::platform::remote_input::RemoteHeld) -> bool {
        if !self.remote_control {
            return false;
        }
        remote_input::release_windows(self, held)
    }

    fn monitors(&self) -> Vec<MonitorStop> {
        if !self.desktop || session_state(self.allow_rdp) != LockState::Unlocked {
            return Vec::new();
        }
        let bindings = match monitors::enumerate() {
            Ok(bindings) => bindings,
            Err(error) => {
                eprintln!("Sill-win: refusing Desktop monitor topology: {error}");
                return Vec::new();
            }
        };
        let stops = order_monitor_stops(
            bindings
                .iter()
                .map(monitors::MonitorBinding::stop)
                .collect(),
        );
        if self.desktop && session_state(self.allow_rdp) == LockState::Unlocked {
            stops
        } else {
            Vec::new()
        }
    }

    fn windows(&self) -> Vec<WindowEntry> {
        if session_state(self.allow_rdp) != LockState::Unlocked {
            return Vec::new();
        }
        self.prune_dynamic();
        let entries = self
            .windows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|w| w.entry())
            .collect();
        if session_state(self.allow_rdp) == LockState::Unlocked {
            entries
        } else {
            Vec::new()
        }
    }

    fn window_suspended(&self, id: u32) -> bool {
        session_state(self.allow_rdp) == LockState::Unlocked
            && self
                .window(id)
                .is_some_and(|window| window.presence() == WindowPresence::Minimized)
    }

    fn lock_state(&self) -> LockState {
        session_state(self.allow_rdp)
    }

    fn facts(&self, window_id: u32) -> Option<WindowFacts> {
        let w = self.window(window_id)?;
        if !w.binding.matches(w.current_owner()) {
            return None;
        }
        let h = w.handle();
        let f = unsafe { GetForegroundWindow() };
        let facts = WindowFacts {
            same_window: true,
            visible: unsafe { IsWindowVisible(h) }.as_bool() && !cloaked(h),
            minimized: unsafe { IsIconic(h) }.as_bool(),
            foreground: !f.is_invalid() && unsafe { GetAncestor(f, GA_ROOT) } == h,
            session_active: session_state(self.allow_rdp) == LockState::Unlocked,
            elevated: runs_elevated(w.binding.owner.0),
            rect: frame_rect(h)?,
        };
        w.binding.matches(w.current_owner()).then_some(facts)
    }

    fn cursor_shape(&self, target: &CaptureTarget) -> Result<Option<CursorShape>, String> {
        if session_state(self.allow_rdp) != LockState::Unlocked {
            return Err("cursor unavailable while locked".into());
        }
        match target {
            CaptureTarget::Window(id) => {
                let window = self.window(*id).ok_or("cursor window is unavailable")?;
                if !window.available(true) {
                    return Err("cursor window changed".into());
                }
                let handle = window.handle();

                let dpi = window_points_dpi(handle).ok_or("cursor window DPI is unavailable")?;
                let shape = cursor::shape(dpi, dpi)?;
                if session_state(self.allow_rdp) != LockState::Unlocked || !window.available(true) {
                    return Err("cursor window changed".into());
                }
                Ok(shape)
            }
            CaptureTarget::Monitor(key) => {
                let before = monitors::resolve(key)?;
                let shape = cursor::shape(before.effective_dpi.0, before.effective_dpi.1)?;
                let after = monitors::resolve(key)?;
                if session_state(self.allow_rdp) != LockState::Unlocked || before != after {
                    return Err("cursor monitor changed".into());
                }
                Ok(shape)
            }
        }
    }

    fn pointer_sample(&self, target: &CaptureTarget) -> Result<Option<PointerSample>, String> {
        if session_state(self.allow_rdp) != LockState::Unlocked {
            return Err("pointer unavailable while locked".into());
        }
        match target {
            CaptureTarget::Window(id) => {
                let window = self.window(*id).ok_or("pointer window is unavailable")?;
                if !window.available(true) {
                    return Err("pointer window changed".into());
                }
                let handle = window.handle();
                let before_frame = frame_rect(handle)
                    .filter(|frame| frame.width > 0 && frame.height > 0)
                    .ok_or("pointer window frame is unavailable")?;
                let (screen_x, screen_y) = cursor::position()?;
                let after_frame = frame_rect(handle).ok_or("pointer window changed")?;
                if session_state(self.allow_rdp) != LockState::Unlocked
                    || !window.available(true)
                    || before_frame != after_frame
                {
                    return Err("pointer window changed".into());
                }
                Ok(Some(PointerSample {
                    screen_x,
                    screen_y,
                    frame: before_frame,
                }))
            }
            CaptureTarget::Monitor(key) => {
                if !self.desktop {
                    return Err("pointer monitor is unavailable".into());
                }
                let before = monitors::resolve(key)?;
                let width = before
                    .bounds
                    .right
                    .checked_sub(before.bounds.left)
                    .filter(|width| *width > 0)
                    .ok_or("pointer monitor width is invalid")?;
                let height = before
                    .bounds
                    .bottom
                    .checked_sub(before.bounds.top)
                    .filter(|height| *height > 0)
                    .ok_or("pointer monitor height is invalid")?;
                let frame = Rect {
                    left: before.bounds.left,
                    top: before.bounds.top,
                    width,
                    height,
                };
                let (screen_x, screen_y) = cursor::position()?;
                let after = monitors::resolve(key)?;
                if session_state(self.allow_rdp) != LockState::Unlocked || before != after {
                    return Err("pointer monitor changed".into());
                }
                Ok(Some(PointerSample {
                    screen_x,
                    screen_y,
                    frame,
                }))
            }
        }
    }

    fn hit_test(&self, window_id: u32) -> Box<dyn HitTest + '_> {
        Box::new(WindowHit(self.window(window_id)))
    }

    fn supports_pen(&self) -> bool {
        self.keyboard && self.pen.available()
    }
    fn check_pen_focus(&self, session: &Arc<AtomicBool>) {
        self.pen.check_focus(self, session);
    }
    fn cancel_pen(&self, session: &Arc<AtomicBool>) {
        self.pen.cancel(session);
    }
    fn send_pen(
        &self,
        session: &Arc<AtomicBool>,
        id: u32,
        pen: &panespan_core::pen::PenInput,
    ) -> bool {
        self.keyboard && self.pen.send(self, session, id, pen)
    }

    fn inject_bound(&self, window_id: u32, actions: &[Action]) -> bool {
        if !self.keyboard {
            return false;
        }
        let Some(target) = self
            .window(window_id)
            .and_then(window_keys::WindowKeys::new)
        else {
            return false;
        };
        if let [Action::Zoom { x, y, delta }] = actions {
            let (Ok(px), Ok(py)) = (i16::try_from(*x), i16::try_from(*y)) else {
                return false;
            };
            if !self.hit_test(window_id).target_at(*x, *y)
                || !self.facts(window_id).is_some_and(|f| {
                    f.foreground
                        && f.same_window
                        && f.session_active
                        && f.visible
                        && !f.minimized
                        && !f.elevated
                })
            {
                return false;
            }
            return target.zoom(px, py, *delta);
        }
        crate::platform::keyboard::deliver(true, &target, actions)
    }

    fn clipboard_images_enabled(&self) -> bool {
        self.clipboard_images && self.clipboard.is_some()
    }
    fn write_clipboard_image(
        &self,
        bytes: &[u8],
        permit: ClipboardPermit,
    ) -> Result<ClipboardSnapshot, String> {
        if !self.clipboard_images_enabled() {
            return Err("clipboard images disabled".into());
        }
        self.clipboard
            .as_ref()
            .ok_or("clipboard unavailable")?
            .write_content("", Some(bytes.to_vec()), permit)
    }
    fn clipboard_available(&self) -> bool {
        self.clipboard.is_some()
    }

    fn read_clipboard(
        &self,
        mut permit: ClipboardPermit,
    ) -> Result<Option<ClipboardSnapshot>, String> {
        if !self.clipboard_images_enabled() {
            permit.image_cap = 0;
        }
        self.clipboard
            .as_ref()
            .ok_or_else(|| "clipboard backend unavailable".to_string())?
            .read(permit)
    }

    fn write_clipboard(
        &self,
        text: &str,
        permit: ClipboardPermit,
    ) -> Result<ClipboardSnapshot, String> {
        self.clipboard
            .as_ref()
            .ok_or_else(|| "clipboard backend unavailable".to_string())?
            .write_content(text, None, permit)
    }

    fn apps_available(&self) -> bool {
        self.apps.is_some()
    }

    fn apps(&self) -> Result<Vec<AppInfo>, String> {
        if session_state(self.allow_rdp) != LockState::Unlocked {
            return Err("apps unavailable while locked".into());
        }
        Ok(self
            .apps
            .as_ref()
            .ok_or_else(|| "apps backend unavailable".to_string())?
            .catalog())
    }

    fn app_icons(&self) -> Result<Vec<AppIcon>, String> {
        if session_state(self.allow_rdp) != LockState::Unlocked {
            return Err("apps unavailable while locked".into());
        }
        Ok(self
            .apps
            .as_ref()
            .ok_or_else(|| "apps backend unavailable".to_string())?
            .icons())
    }

    fn app_updated_dates(&self) -> (std::collections::BTreeMap<String, f64>, Vec<String>) {
        let mut dates = std::collections::BTreeMap::new();
        let mut system = Vec::new();
        if session_state(self.allow_rdp) != LockState::Unlocked {
            return (dates, system);
        }
        let Some(apps) = self.apps.as_ref() else {
            return (dates, system);
        };
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs() as f64);
        for record in apps.records() {
            let Some(exe) = record.expected_exe.as_deref() else {
                continue;
            };
            if exe.starts_with(r"c:\windows\") {
                system.push(record.info.bundle_id.clone());
            }
            if let Ok(meta) = std::fs::metadata(exe) {
                if let Ok(modified) = meta.modified() {
                    if let Ok(since) = modified.duration_since(std::time::UNIX_EPOCH) {
                        let secs = since.as_secs() as f64;
                        if secs > 0.0 && secs <= now_secs {
                            dates.insert(record.info.bundle_id.clone(), secs);
                        }
                    }
                }
            }
        }
        system.sort();
        (dates, system)
    }

    fn start_thumbnail(
        &self,
        window_id: u32,
        permit: CatalogPermit,
    ) -> Result<Box<dyn ThumbnailJob>, String> {
        let window = self.window(window_id).ok_or("unknown window")?;
        let stop = Arc::new(AtomicBool::new(false));
        let guard = Arc::new(ThumbnailGuard {
            window,
            permit: permit.clone(),
            stop: stop.clone(),
        });
        if !guard.allowed() {
            return Err("window unavailable".into());
        }
        let (send, result) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("panespan-thumbnail-mta".into())
            .spawn(move || {
                let _ = send.send(video::thumbnail(guard));
            })
            .map_err(|e| format!("start thumbnail worker: {e}"))?;
        Ok(Box::new(WindowsThumbnailJob {
            permit,
            stop,
            result: Some(result),
            thread: Some(thread),
        }))
    }

    fn launch_app(&self, bundle_id: &str, permit: AppPermit) -> Result<u32, String> {
        if session_state(self.allow_rdp) != LockState::Unlocked || !permit.allowed() {
            return Err("app launch denied".into());
        }
        self.prune_dynamic();
        let backend = self
            .apps
            .as_ref()
            .ok_or_else(|| "apps backend unavailable".to_string())?;
        let baseline: HashSet<isize> = top_level()?
            .into_iter()
            .map(|window| window.0 as isize)
            .collect();
        let record = backend.launch(bundle_id, permit.clone())?;
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut last_summary = apps_launch::LaunchPollSummary::default();
        while Instant::now() < deadline {
            if !permit.allowed() || session_state(self.allow_rdp) != LockState::Unlocked {
                permit.cancel();
                return Err("app launch cancelled".into());
            }
            self.prune_dynamic();
            let admitted: HashSet<isize> = self
                .windows
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|window| window.binding.hwnd)
                .collect();
            let candidates: Vec<(isize, Option<String>, Option<String>, bool)> = top_level()?
                .into_iter()
                .filter_map(|handle| {
                    let raw = handle.0 as isize;
                    (!admitted.contains(&raw)).then(|| {
                        let aumid = window_aumid(handle);
                        let owner_info = owner(handle);
                        let exe_path = owner_info.and_then(|(pid, _)| process_image_path(pid));
                        let eligible = streamable(handle)
                            && owner_info.is_some_and(|(pid, _)| !runs_elevated(pid));
                        (raw, aumid, exe_path, eligible)
                    })
                })
                .collect();
            let (matched, mut summary) = apps_launch::matching_launch_candidates(
                &baseline,
                candidates.iter().map(|(hwnd, aumid, exe_path, eligible)| {
                    apps_launch::LaunchWindowCandidate {
                        hwnd: *hwnd,
                        aumid: aumid.as_deref(),
                        process_path: exe_path.as_deref(),
                        eligible: *eligible,
                    }
                }),
                &record.match_key,
                record.expected_exe.as_deref(),
            );
            for (raw, match_kind) in matched {
                let handle = HWND(raw as *mut _);
                let id = self.next_id.fetch_add(1, Ordering::SeqCst);
                let Ok(window) = Window::admit_dynamic(
                    id,
                    raw,
                    self.marker.clone(),
                    record.info.name.clone(),
                    record.info.bundle_id.clone(),
                    self.allow_rdp,
                ) else {
                    summary.admit_failed += 1;
                    continue;
                };
                let window = Arc::new(window);
                let verified_aumid = window_aumid(handle);
                let verified_exe = owner(handle).and_then(|(pid, _)| process_image_path(pid));
                if !permit.allowed()
                    || session_state(self.allow_rdp) != LockState::Unlocked
                    || apps_launch::candidate_matches_record(
                        verified_aumid.as_deref(),
                        verified_exe.as_deref(),
                        &record.match_key,
                        record.expected_exe.as_deref(),
                    )
                    .is_none()
                {
                    summary.reverify_failed += 1;
                    continue;
                }
                self.windows
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(window);
                eprintln!(
                    "{}",
                    apps_launch::format_launch_matched(
                        &record,
                        id,
                        match_kind,
                        verified_exe.as_deref()
                    )
                );
                return Ok(id);
            }
            last_summary = summary;
            std::thread::sleep(Duration::from_millis(25));
        }
        permit.cancel();
        Err(apps_launch::format_launch_timeout(&record, &last_summary))
    }

    fn window_command(
        &self,
        window_id: u32,
        command: SupportedWindowCommand,
        permit: WindowCommandPermit,
    ) -> Result<WindowCommandOutcome, String> {
        let window = self.window(window_id).ok_or("unknown window")?;
        let handle = window.handle();
        let eligible = || {
            let current_owner = owner(handle);
            permit.allowed()
                && session_state(self.allow_rdp) == LockState::Unlocked
                && window.marked()
                && window.binding.matches(current_owner)
                && streamable(handle)
                && !unsafe { IsIconic(handle) }.as_bool()
                && current_owner.is_some_and(|(pid, _)| !runs_elevated(pid))
        };
        if !eligible() {
            return Err("window command denied".into());
        }
        let system_command = match command {
            SupportedWindowCommand::Close => SC_CLOSE,
            SupportedWindowCommand::Minimize => SC_MINIMIZE,
        };

        if !eligible() {
            return Err("window command target changed".into());
        }
        let mut message_result = 0usize;
        let sent = unsafe {
            SetLastError(WIN32_ERROR(0));
            SendMessageTimeoutW(
                handle,
                WM_SYSCOMMAND,
                WPARAM(system_command as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT | SMTO_BLOCK,
                250,
                Some(&mut message_result),
            )
        };
        if sent.0 != 0 {
            Ok(WindowCommandOutcome::Done)
        } else if unsafe { GetLastError() } == ERROR_TIMEOUT {
            Ok(WindowCommandOutcome::NoAnswer)
        } else {
            Ok(WindowCommandOutcome::Refused)
        }
    }

    fn fit_window(
        &self,
        window_id: u32,
        points: (f64, f64),
        permit: WindowCommandPermit,
    ) -> Result<FitOutcome, String> {
        let window = self.window(window_id).ok_or("unknown window")?;
        fit_target(&WindowFit(window), points, &permit)
    }

    fn restore_window(&self, window_id: u32, record: &FitRecord) -> RestoreOutcome {
        match self.window(window_id) {
            Some(window) => restore_target(&WindowFit(window), record),
            None => RestoreOutcome::Gone,
        }
    }

    fn start_video(
        &self,
        target: CaptureTarget,
        fps: u32,
        bitrate: u32,
        sink: Arc<dyn VideoSink>,
    ) -> Result<Box<dyn VideoStream>, String> {
        self.start_video_scaled(target, fps, bitrate, 1, sink)
    }

    fn start_video_scaled(
        &self,
        target: CaptureTarget,
        fps: u32,
        bitrate: u32,
        scale: u32,
        sink: Arc<dyn VideoSink>,
    ) -> Result<Box<dyn VideoStream>, String> {
        let guard = match target {
            CaptureTarget::Window(window_id) => {
                CaptureGuard::Window(self.window(window_id).ok_or_else(|| {
                    CaptureFailure::new(
                        CaptureTargetKind::Window(window_id),
                        CaptureStep::StartVideo,
                        CaptureCause::UnknownWindow,
                    )
                    .format_line()
                })?)
            }
            CaptureTarget::Monitor(key) => {
                if let Err(cause) = capture_diag::check_monitor_start_prereqs(
                    self.desktop,
                    session_state(self.allow_rdp),
                ) {
                    return Err(CaptureFailure::new(
                        CaptureTargetKind::Monitor,
                        CaptureStep::StartVideo,
                        cause,
                    )
                    .format_line());
                }
                let binding = monitors::resolve(&key).map_err(|err| {
                    CaptureFailure::new(
                        CaptureTargetKind::Monitor,
                        CaptureStep::StartVideo,
                        CaptureCause::MonitorResolve(err),
                    )
                    .format_line()
                })?;
                CaptureGuard::Monitor(MonitorGuard {
                    expected: GuardedSink::monitor_facts(&binding),
                })
            }
        };
        let guarded = Arc::new(GuardedSink {
            guard,
            sink,
            latch: GuardLatch::default(),
            allow_rdp: self.allow_rdp,
            revoked: std::sync::OnceLock::new(),
        });
        if let Err(failure) = guarded.check_target(CaptureStep::StartVideo, None, false) {
            guarded.finished();
            return Err(failure.format_line());
        }

        video::start(
            video::CaptureMode::Hardware { fps, bitrate },
            scale,
            guarded,
        )
    }
}

pub struct Advertisement {
    instance: *mut DNS_SERVICE_INSTANCE,
    cancel: Box<DNS_SERVICE_CANCEL>,
    request: Box<DNS_SERVICE_REGISTER_REQUEST>,
}

unsafe impl Send for Advertisement {}

unsafe extern "system" fn registered(
    _status: u32,
    _ctx: *const core::ffi::c_void,
    instance: *const DNS_SERVICE_INSTANCE,
) {
    if !instance.is_null() {
        unsafe { DnsServiceFreeInstance(instance) };
    }
}

fn interface_index(ip: std::net::Ipv4Addr) -> Result<u32, String> {
    unsafe {
        let mut size = 0u32;
        let _ = GetIpAddrTable(None, &mut size, false);
        let mut buf = vec![0u64; (size as usize / 8) + 1];
        let table = buf.as_mut_ptr() as *mut MIB_IPADDRTABLE;
        if GetIpAddrTable(Some(table), &mut size, false) != 0 {
            return Err("could not read this PC's addresses".into());
        }
        let rows =
            std::slice::from_raw_parts((*table).table.as_ptr(), (*table).dwNumEntries as usize);
        let want = u32::from_ne_bytes(ip.octets());
        rows.iter()
            .find(|r| r.dwAddr == want)
            .map(|r| r.dwIndex)
            .ok_or_else(|| format!("{ip} is not an address of this PC"))
    }
}

impl Advertisement {
    pub fn start(
        name: &str,
        ip: std::net::Ipv4Addr,
        port: u16,
        recognition_key: &[u8; 32],
    ) -> Result<Advertisement, String> {
        let record =
            advert::record(name, recognition_key, None).ok_or("the random source failed")?;
        let instance_name = wide(&record.instance_name());
        let host_name = wide(&record.host_name());
        let txt_keys: Vec<Vec<u16>> = record.txt.iter().map(|(k, _)| wide(k)).collect();
        let txt_values: Vec<Vec<u16>> = record.txt.iter().map(|(_, v)| wide(v)).collect();
        let keys: Vec<PCWSTR> = txt_keys.iter().map(|k| PCWSTR(k.as_ptr())).collect();
        let values: Vec<PCWSTR> = txt_values.iter().map(|v| PCWSTR(v.as_ptr())).collect();
        let address = u32::from_ne_bytes(ip.octets());
        let index = interface_index(ip)?;
        unsafe {
            let instance = DnsServiceConstructInstance(
                PCWSTR(instance_name.as_ptr()),
                PCWSTR(host_name.as_ptr()),
                Some(&address),
                None,
                port,
                0,
                0,
                keys.len() as u32,
                keys.as_ptr(),
                values.as_ptr(),
            );
            if instance.is_null() {
                return Err("could not build the Bonjour record".into());
            }
            let mut request = Box::new(DNS_SERVICE_REGISTER_REQUEST {
                Version: DNS_QUERY_REQUEST_VERSION1.0,
                InterfaceIndex: index,
                pServiceInstance: instance,
                pRegisterCompletionCallback: Some(registered),
                pQueryContext: std::ptr::null_mut(),
                hCredentials: HANDLE::default(),
                unicastEnabled: false.into(),
            });
            let mut cancel = Box::new(DNS_SERVICE_CANCEL::default());
            let status = DnsServiceRegister(request.as_mut(), Some(cancel.as_mut()));
            if status != DNS_REQUEST_PENDING as u32 {
                DnsServiceFreeInstance(instance);
                return Err(format!("Bonjour registration failed ({status})"));
            }
            println!("Advertising _sill._tcp on interface {index} only.");
            Ok(Advertisement {
                instance,
                cancel,
                request,
            })
        }
    }
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        unsafe {
            let _ = &self.cancel;
            self.request.pServiceInstance = self.instance;

            let request: *mut DNS_SERVICE_REGISTER_REQUEST = &mut *self.request;
            let _ = DnsServiceDeRegister(request, None);
            std::mem::forget(std::mem::replace(
                &mut self.request,
                Box::new(std::mem::zeroed()),
            ));
        }
    }
}
