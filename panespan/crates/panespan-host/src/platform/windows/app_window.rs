use crate::app::scene::{self, Align, Paint, Scene, Theme};
use crate::app::settings;
use crate::app::state::{Action, Effect, Page, Run, State};
use panespan_core::trust::{ClipboardMode, Store};
use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_RETURN, VK_SHIFT,
    VK_SPACE, VK_TAB,
};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("SillWinApp");
const TRAY: u32 = WM_APP + 1;
const TIMER: usize = 1;
const TICK_MS: u32 = 200;
const WM_MOUSELEAVE: u32 = 0x02A3;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);
const MENU_OPEN: usize = 1;
const MENU_RUN: usize = 2;
const MENU_FILES: usize = 3;
const MENU_QUIT: usize = 4;

const STOP_GRACE: Duration = Duration::from_secs(5);

const KILL_WAIT: Duration = Duration::from_secs(2);

const SAVE_FLUSH_WAIT: Duration = Duration::from_secs(2);

#[link(name = "kernel32")]
extern "system" {
    fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
    fn GetStdHandle(which: u32) -> isize;
    fn GetConsoleMode(handle: isize, mode: *mut u32) -> i32;
    fn FreeConsole() -> i32;
    fn CreateJobObjectW(attributes: *const core::ffi::c_void, name: *const u16) -> isize;
    fn SetInformationJobObject(
        job: isize,
        class: i32,
        info: *const core::ffi::c_void,
        size: u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
    fn CloseHandle(handle: isize) -> i32;
}

#[link(name = "ntdll")]
extern "system" {
    fn NtResumeProcess(process: isize) -> i32;
}

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

fn kill_on_close_job() -> Option<isize> {
    const _: () = assert!(std::mem::size_of::<usize>() == 8);
    let mut limits = [0u64; 18];
    limits[2] = 0x2000;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());

        if job == 0 {
            return None;
        }
        if SetInformationJobObject(job, 9, limits.as_ptr().cast(), 144) == 0 {
            CloseHandle(job);
            return None;
        }
        Some(job)
    }
}

#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        key: isize,
        subkey: *const u16,
        value: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut core::ffi::c_void,
        size: *mut u32,
    ) -> i32;
}

struct Host {
    child: Child,

    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    kill_at: Option<Instant>,
}

struct App {
    window: HWND,
    store: Store,
    dir: PathBuf,
    state: State,
    drawn: Option<State>,
    scene: Scene,
    theme: &'static Theme,
    dpi: u32,
    hover: Option<usize>,
    focus: Option<usize>,
    pressed: Option<usize>,
    tracking: bool,
    host: Option<Host>,
    saver: crate::app::SettingsWriter,
    started: Instant,
    ticks: u32,
    icon: HICON,
    tip: String,

    tray_ok: bool,

    job: Option<isize>,

    quit: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<T>(f: impl FnOnce(&mut App) -> T) -> Option<T> {
    APP.with(|cell| {
        cell.try_borrow_mut()
            .ok()
            .and_then(|mut app| app.as_mut().map(f))
    })
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn colour(rgb: u32) -> COLORREF {
    COLORREF(((rgb & 0xFF) << 16) | (rgb & 0xFF00) | (rgb >> 16))
}

fn light_theme() -> bool {
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let value = wide("AppsUseLightTheme");
    let (mut data, mut size) = (0u32, 4u32);

    let read = unsafe {
        RegGetValueW(
            0x8000_0001u32 as i32 as isize,
            key.as_ptr(),
            value.as_ptr(),
            0x10,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut _,
            &mut size,
        )
    };
    read == 0 && data == 1
}

const CF_UNICODETEXT: u32 = 13;

fn copy_to_clipboard(window: HWND, text: &str) -> Result<(), String> {
    let utf16 = wide(text);
    let byte_len = utf16.len() * std::mem::size_of::<u16>();
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, byte_len)
            .map_err(|e| format!("allocate clipboard memory: {e}"))?;
        let ptr = GlobalLock(mem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err("lock clipboard memory".into());
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr().cast::<u8>(), ptr.cast::<u8>(), byte_len);
        let _ = GlobalUnlock(mem);
        if let Err(e) = OpenClipboard(Some(window)) {
            let _ = GlobalFree(Some(mem));
            return Err(format!("open clipboard: {e}"));
        }
        if let Err(e) = EmptyClipboard() {
            let _ = CloseClipboard();
            let _ = GlobalFree(Some(mem));
            return Err(format!("empty clipboard: {e}"));
        }
        if let Err(e) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))) {
            let _ = CloseClipboard();
            let _ = GlobalFree(Some(mem));
            return Err(format!("set clipboard data: {e}"));
        }
        let _ = CloseClipboard();
    }
    Ok(())
}

unsafe fn paint(dc: HDC, scene: &Scene, scale: i32) {
    let px = |v: i32| v * scale / 96;
    let bounds = |r: &scene::Rect| RECT {
        left: px(r.x),
        top: px(r.y),
        right: px(r.x + r.w),
        bottom: px(r.y + r.h),
    };
    SetBkMode(dc, TRANSPARENT);
    for item in &scene.paints {
        match item {
            Paint::Fill {
                rect,
                radius,
                color,
            } => {
                let brush = CreateSolidBrush(colour(*color));
                let b = bounds(rect);
                if *radius == 0 {
                    FillRect(dc, &b, brush);
                } else {
                    let old_brush = SelectObject(dc, brush.into());
                    let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
                    let d = px(2 * radius).min(b.right - b.left).min(b.bottom - b.top);

                    let _ = RoundRect(dc, b.left, b.top, b.right + 1, b.bottom + 1, d, d);
                    SelectObject(dc, old_pen);
                    SelectObject(dc, old_brush);
                }
                let _ = DeleteObject(brush.into());
            }
            Paint::Stroke {
                rect,
                radius,
                color,
                width,
            } => {
                let pen = CreatePen(PS_INSIDEFRAME, px(*width).max(1), colour(*color));
                let old_pen = SelectObject(dc, pen.into());
                let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
                let b = bounds(rect);
                let d = px(2 * radius).min(b.right - b.left).min(b.bottom - b.top);
                let _ = RoundRect(dc, b.left, b.top, b.right, b.bottom, d, d);
                SelectObject(dc, old_brush);
                SelectObject(dc, old_pen);
                let _ = DeleteObject(pen.into());
            }
            Paint::Scrim { rect, color, alpha } => {
                let b = bounds(rect);
                let dot_dc = CreateCompatibleDC(Some(dc));
                let dot = CreateCompatibleBitmap(dc, 1, 1);
                let old = SelectObject(dot_dc, dot.into());
                SetPixel(dot_dc, 0, 0, colour(*color));
                let blend = BLENDFUNCTION {
                    BlendOp: 0,
                    BlendFlags: 0,
                    SourceConstantAlpha: *alpha,
                    AlphaFormat: 0,
                };
                let _ = GdiAlphaBlend(
                    dc,
                    b.left,
                    b.top,
                    b.right - b.left,
                    b.bottom - b.top,
                    dot_dc,
                    0,
                    0,
                    1,
                    1,
                    blend,
                );
                SelectObject(dot_dc, old);
                let _ = DeleteObject(dot.into());
                let _ = DeleteDC(dot_dc);
            }
            Paint::Text {
                rect,
                text,
                size,
                bold,
                color,
                align,
                wrap,
            } => {
                let face = wide(scene::FONT);
                let font = CreateFontW(
                    -px(*size),
                    0,
                    0,
                    0,
                    if *bold { 600 } else { 400 },
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    PCWSTR(face.as_ptr()),
                );
                let old = SelectObject(dc, font.into());
                SetTextColor(dc, colour(*color));
                let mut b = bounds(rect);
                let side = match align {
                    Align::Left => DT_LEFT,
                    Align::Center => DT_CENTER,
                    Align::Right => DT_RIGHT,
                };
                let how = if *wrap {
                    DT_WORDBREAK | DT_NOPREFIX | side
                } else {
                    DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX | side
                };
                let mut words: Vec<u16> = text.encode_utf16().collect();
                DrawTextW(dc, &mut words, &mut b, how);
                SelectObject(dc, old);
                let _ = DeleteObject(font.into());
            }
            Paint::Qr {
                rect,
                size,
                modules,
            } => {
                let b = bounds(rect);
                let white = CreateSolidBrush(colour(0xFFFFFF));
                let old_brush = SelectObject(dc, white.into());
                let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
                let d = px(16).min(b.right - b.left).min(b.bottom - b.top);
                let _ = RoundRect(dc, b.left, b.top, b.right + 1, b.bottom + 1, d, d);
                SelectObject(dc, old_pen);
                SelectObject(dc, old_brush);
                let _ = DeleteObject(white.into());

                let n = *size as i32;
                if n > 0 && modules.len() == (n * n) as usize {
                    let side_px = (b.right - b.left).min(b.bottom - b.top);
                    let cell = (side_px / (n + 8)).max(1);
                    let qr_px = cell * n;
                    let ox = b.left + (b.right - b.left - qr_px) / 2;
                    let oy = b.top + (b.bottom - b.top - qr_px) / 2;
                    let black = CreateSolidBrush(colour(0x000000));
                    for row in 0..n {
                        let mut col = 0;
                        while col < n {
                            if modules[(row * n + col) as usize] {
                                let start = col;
                                while col < n && modules[(row * n + col) as usize] {
                                    col += 1;
                                }
                                let run = RECT {
                                    left: ox + start * cell,
                                    top: oy + row * cell,
                                    right: ox + col * cell,
                                    bottom: oy + (row + 1) * cell,
                                };
                                FillRect(dc, &run, black);
                            } else {
                                col += 1;
                            }
                        }
                    }
                    let _ = DeleteObject(black.into());
                }
            }
        }
    }
}

unsafe fn make_icon(size: i32) -> HICON {
    let screen = GetDC(None);
    let dc = CreateCompatibleDC(Some(screen));
    let picture = CreateCompatibleBitmap(screen, size, size);
    let mask = CreateBitmap(size, size, 1, 1, None);
    let old = SelectObject(dc, picture.into());
    let whole = RECT {
        left: 0,
        top: 0,
        right: size,
        bottom: size,
    };
    let tile = CreateSolidBrush(colour(scene::DARK.surface));
    FillRect(dc, &whole, tile);
    let _ = DeleteObject(tile.into());
    paint(dc, &scene::icon(size), 96);
    SelectObject(dc, mask.into());

    FillRect(dc, &whole, HBRUSH(GetStockObject(BLACK_BRUSH).0));
    SelectObject(dc, old);
    let info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: picture,
    };
    let icon = CreateIconIndirect(&info).unwrap_or_default();
    let _ = DeleteObject(picture.into());
    let _ = DeleteObject(mask.into());
    let _ = DeleteDC(dc);
    ReleaseDC(None, screen);
    icon
}

impl App {
    fn tray(&self, message: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE) -> bool {
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        for (slot, unit) in data.szTip.iter_mut().zip(self.tip.encode_utf16().take(127)) {
            *slot = unit;
        }
        unsafe { Shell_NotifyIconW(message, &data).as_bool() }
    }

    fn tray_again(&mut self) {
        self.tray_ok = self.tray(NIM_ADD);
        unsafe {
            if !self.tray_ok && !IsWindowVisible(self.window).as_bool() {
                let _ = ShowWindow(self.window, SW_SHOWMINNOACTIVE);
            }
        }
    }

    fn tip_now(&self) -> String {
        match &self.state.run {
            Run::Running if self.state.off_console_blocks_sharing() => {
                "Sill-win: paused (Remote Desktop session)".into()
            }
            Run::Running => match self.state.connected() {
                0 => "Sill-win: sharing, no device connected".into(),
                1 => "Sill-win: sharing, 1 device connected".into(),
                n => format!("Sill-win: sharing, {n} devices connected"),
            },
            Run::Starting => "Sill-win: starting".into(),
            Run::Stopping => "Sill-win: stopping".into(),
            Run::Stopped => "Sill-win: not sharing".into(),
            Run::Failed(_) => "Sill-win: sharing stopped".into(),
        }
    }

    fn spawn(&mut self, args: Vec<String>) {
        let Some(job) = self.job else {
            return self.state.spawn_failed(
                "The host was not started: Windows gave this app no way to end it if the app stops.".into(),
            );
        };
        let started = std::env::current_exe().and_then(|exe| {
            Command::new(exe)
                .args(args)
                .arg("--store")
                .arg(&self.dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
                .spawn()
        });
        let mut child = match started {
            Ok(child) => child,
            Err(e) => {
                return self
                    .state
                    .spawn_failed(format!("The host could not start: {e}"))
            }
        };

        let process = child.as_raw_handle() as isize;
        let running =
            unsafe { AssignProcessToJobObject(job, process) != 0 && NtResumeProcess(process) >= 0 };
        if !running {
            let _ = child.kill();
            return self.state.spawn_failed(
                "The host was not started: Windows would not tie it to this app, so it could have kept running without it.".into(),
            );
        }
        let (send, lines) = mpsc::channel();
        if let Some(out) = child.stdout.take() {
            let send = send.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if send.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        if let Some(err) = child.stderr.take() {
            std::thread::spawn(move || {
                for line in BufReader::new(err).lines().map_while(Result::ok) {
                    if send.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        let stdin = child.stdin.take();
        self.host = Some(Host {
            child,
            stdin,
            lines,
            kill_at: None,
        });
    }

    fn perform(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::SaveSettings => {
                    if let Err(why) = self
                        .saver
                        .enqueue(self.state.settings.clone(), crate::app::SaveKind::Normal)
                    {
                        self.state.notice = Some(format!("The settings could not be saved: {why}"));
                    }
                }
                Effect::SaveRdpSetting(on) => {
                    if let Err(why) = self
                        .saver
                        .enqueue(self.state.settings.clone(), crate::app::SaveKind::Rdp(on))
                    {
                        let more = self.state.rdp_save_failed(on, &why);
                        self.perform(more);
                    }
                }
                Effect::SaveClipboard(on) => {
                    let mode = if on {
                        ClipboardMode::Session
                    } else {
                        ClipboardMode::Off
                    };
                    match self.store.save_clipboard(mode) {
                        Ok(()) => self.state.clipboard_saved(on),
                        Err(e) => {
                            let more = self.state.clipboard_save_failed(on, &e.to_string());
                            self.perform(more);
                        }
                    }
                }
                Effect::SaveRemoteControl(on) => match self.store.save_remote_control(on) {
                    Ok(()) => self.state.remote_control_saved(on),
                    Err(e) => {
                        let more = self.state.remote_control_save_failed(on, &e.to_string());
                        self.perform(more);
                    }
                },
                Effect::Spawn(args) => self.spawn(args),
                Effect::StopHost => {
                    if let Some(host) = &mut self.host {
                        host.stdin = None;
                        host.kill_at = Some(Instant::now() + STOP_GRACE);
                    }
                }
                Effect::RemoveDevice(fingerprint) => {
                    if let Err(e) = self.store.revoke(&fingerprint) {
                        self.state.notice = Some(format!("The device could not be removed: {e}"));
                    }
                }
                Effect::LoadDevices => self.load_devices(),
                Effect::CopyText { target, text } => {
                    let action = match copy_to_clipboard(self.window, &text) {
                        Ok(()) => Action::CopyResult {
                            target,
                            ok: true,
                            reason: None,
                        },
                        Err(reason) => Action::CopyResult {
                            target,
                            ok: false,
                            reason: Some(reason),
                        },
                    };
                    let more = self.state.act(action);
                    self.perform(more);
                }
                Effect::OpenFiles => {
                    if let Some(dir) = crate::files_store::default_dir() {
                        let _ = std::fs::create_dir_all(&dir);
                        let path = wide(&dir.to_string_lossy());
                        unsafe {
                            ShellExecuteW(
                                Some(self.window),
                                w!("open"),
                                PCWSTR(path.as_ptr()),
                                None,
                                None,
                                SW_SHOWNORMAL,
                            );
                        }
                    }
                }
                Effect::Quit => self.quit = true,
            }
        }
    }

    fn load_devices(&mut self) {
        if let Ok((devices, removed)) = crate::app::devices(&self.store) {
            self.state.set_devices(devices, removed);
        }
    }

    fn act(&mut self, action: Action) {
        let effects = self.state.act(action);
        self.perform(effects);
        self.refresh();
    }

    fn tick(&mut self) {
        self.ticks = self.ticks.wrapping_add(1);
        let save_effects = crate::app::apply_save_outcomes(&mut self.state, &mut self.saver);
        self.perform(save_effects);
        let mut ended = None;
        if let Some(host) = &mut self.host {
            while let Ok(line) = host.lines.try_recv() {
                let _ = crate::app::append_host_log(&self.dir, &line);
                self.state.host_line(&line);
            }
            match host.child.try_wait() {
                Ok(Some(status)) => {
                    while let Ok(line) = host.lines.recv_timeout(Duration::from_millis(100)) {
                        let _ = crate::app::append_host_log(&self.dir, &line);
                        self.state.host_line(&line);
                    }
                    ended = Some(status.code());
                }

                Ok(None) | Err(_) => {
                    if host.kill_at.is_some_and(|at| Instant::now() >= at)
                        && host.child.kill().is_err()
                    {
                        self.state.notice =
                            Some("The host is not stopping. Quitting Sill-win ends it.".into());
                    }
                }
            }
        }
        if let Some(code) = ended {
            self.host = None;
            let next = self.state.host_exited(code);
            self.perform(next);
        }
        self.state.tick(self.started.elapsed().as_secs());

        if self.ticks % 10 == 0 {
            self.state.set_off_console(super::is_off_console());
            if self.state.page == Page::Devices || self.state.code.is_some() {
                self.load_devices();
            }
            if !self.state.active() {
                self.state.lan =
                    settings::pick_lan(&settings::route_address().into_iter().collect::<Vec<_>>());
            }
        }
        self.refresh();
    }

    fn refresh(&mut self) {
        if self.drawn.as_ref() != Some(&self.state) {
            let before = std::mem::take(&mut self.scene.hits);
            self.scene = scene::build(&self.state, self.theme, self.hover, self.focus);
            if self.scene.hits != before {
                self.hover = None;
                self.focus = None;
                self.pressed = None;
                self.scene = scene::build(&self.state, self.theme, None, None);
            }
            self.drawn = Some(self.state.clone());
            unsafe {
                let _ = InvalidateRect(Some(self.window), None, false);
            }
        }
        let tip = self.tip_now();
        if tip != self.tip {
            self.tip = tip;
            if !self.tray(NIM_MODIFY) {
                self.tray_again();
            }
        }
    }

    fn rebuild(&mut self) {
        self.scene = scene::build(&self.state, self.theme, self.hover, self.focus);
        unsafe {
            let _ = InvalidateRect(Some(self.window), None, false);
        }
    }

    fn at(&self, lparam: LPARAM) -> Option<usize> {
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        let dpi = self.dpi.max(1) as i32;
        self.scene.hit(x * 96 / dpi, y * 96 / dpi)
    }

    fn draw(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(self.window, &mut ps);
            let scale = self.dpi as i32;
            let (w, h) = (scene::WIDTH * scale / 96, scene::HEIGHT * scale / 96);

            let back = CreateCompatibleDC(Some(dc));
            let bitmap = CreateCompatibleBitmap(dc, w, h);
            let old = SelectObject(back, bitmap.into());
            paint(back, &self.scene, scale);
            let _ = BitBlt(dc, 0, 0, w, h, Some(back), 0, 0, SRCCOPY);
            SelectObject(back, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(back);
            let _ = EndPaint(self.window, &ps);
        }
    }

    fn stop_for_good(&mut self) {
        if let Some(mut host) = self.host.take() {
            host.stdin = None;
            let grace = match host.kill_at {
                Some(at) => at.saturating_duration_since(Instant::now()),
                None => STOP_GRACE,
            };
            crate::app::stop_child(&mut host.child, grace, KILL_WAIT);
        }
        self.tray(NIM_DELETE);
    }
}

fn title_bar(window: HWND, theme: &Theme) {
    let dark = windows::core::BOOL::from(theme == &scene::DARK);
    unsafe {
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            4,
        );
    }
}

fn show(window: HWND) {
    unsafe {
        let _ = ShowWindow(window, SW_SHOW);
        let _ = ShowWindow(window, SW_RESTORE);
        let _ = SetForegroundWindow(window);
    }
}

unsafe fn tray_menu(window: HWND) {
    let Some(active) = with_app(|app| app.state.active()) else {
        return;
    };
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, w!("Open Sill-win"));
    let run = if active {
        w!("Stop sharing")
    } else {
        w!("Start sharing")
    };
    let _ = AppendMenuW(menu, MF_STRING, MENU_RUN, run);
    let _ = AppendMenuW(menu, MF_STRING, MENU_FILES, w!("Open received files"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit"));
    let mut at = POINT::default();
    let _ = GetCursorPos(&mut at);

    let _ = SetForegroundWindow(window);
    let chosen = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON,
        at.x,
        at.y,
        None,
        window,
        None,
    );
    let _ = DestroyMenu(menu);
    match chosen.0 as usize {
        MENU_OPEN => show(window),
        MENU_RUN => {
            with_app(|app| app.act(if active { Action::Stop } else { Action::Start }));
        }
        MENU_FILES => {
            with_app(|app| app.act(Action::OpenFiles));
        }
        MENU_QUIT => {
            with_app(|app| app.act(Action::Quit));
        }
        _ => {}
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_PAINT => {
            if with_app(|app| app.draw()).is_none() {
                return DefWindowProcW(window, message, wparam, lparam);
            }
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_TIMER => {
            with_app(App::tick);
        }
        WM_MOUSEMOVE => {
            with_app(|app| {
                if !app.tracking {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: window,
                        dwHoverTime: 0,
                    };
                    app.tracking = TrackMouseEvent(&mut track).is_ok();
                }
                let over = app.at(lparam);
                if over != app.hover {
                    app.hover = over;
                    app.rebuild();
                }
            });
        }
        WM_MOUSELEAVE => {
            with_app(|app| {
                app.tracking = false;
                app.pressed = None;
                if app.hover.take().is_some() {
                    app.rebuild();
                }
            });
        }
        WM_LBUTTONDOWN => {
            with_app(|app| app.pressed = app.at(lparam));
        }
        WM_LBUTTONUP => {
            with_app(|app| {
                let over = app.at(lparam);
                if let Some(index) = app.pressed.take().filter(|p| Some(*p) == over) {
                    let action = app.scene.hits[index].action.clone();
                    app.act(action);
                }
            });
        }
        WM_KEYDOWN => {
            with_app(|app| {
                let count = app.scene.hits.len();
                let key = wparam.0 as u16;
                if key == VK_TAB.0 && count > 0 {
                    let back = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    app.focus = Some(match (app.focus, back) {
                        (None, false) => 0,
                        (None, true) => count - 1,
                        (Some(i), false) => (i + 1) % count,
                        (Some(i), true) => (i + count - 1) % count,
                    });
                    app.rebuild();
                } else if key == VK_RETURN.0 || key == VK_SPACE.0 {
                    if let Some(hit) = app.focus.and_then(|i| app.scene.hits.get(i)) {
                        let action = hit.action.clone();
                        app.act(action);
                    }
                } else if key == VK_ESCAPE.0 {
                    app.act(Action::No);
                }
            });
        }
        WM_DPICHANGED => {
            let to = &*(lparam.0 as *const RECT);
            with_app(|app| app.dpi = (wparam.0 & 0xFFFF) as u32);
            let _ = SetWindowPos(
                window,
                None,
                to.left,
                to.top,
                to.right - to.left,
                to.bottom - to.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            with_app(App::rebuild);
        }
        WM_SETTINGCHANGE => {
            with_app(|app| {
                let theme = if light_theme() {
                    &scene::LIGHT
                } else {
                    &scene::DARK
                };
                if theme != app.theme {
                    app.theme = theme;
                    title_bar(window, theme);
                    app.rebuild();
                }
            });
            return DefWindowProcW(window, message, wparam, lparam);
        }
        TRAY => match lparam.0 as u32 & 0xFFFF {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => show(window),
            WM_RBUTTONUP | WM_CONTEXTMENU => tray_menu(window),
            _ => {}
        },
        WM_CLOSE => match with_app(|app| (app.state.active(), app.tray_ok)) {
            Some((true, true)) => {
                let _ = ShowWindow(window, SW_HIDE);
            }

            Some((true, false)) => {
                let _ = ShowWindow(window, SW_MINIMIZE);
            }
            _ => {
                let _ = DestroyWindow(window);
            }
        },
        WM_DESTROY => {
            with_app(App::stop_for_good);
            PostQuitMessage(0);
        }
        other => {
            if other != 0 && other == TASKBAR_CREATED.load(Ordering::Relaxed) {
                with_app(App::tray_again);
            }
            return DefWindowProcW(window, message, wparam, lparam);
        }
    }

    if with_app(|app| std::mem::take(&mut app.quit)) == Some(true) {
        let _ = DestroyWindow(window);
    }
    LRESULT(0)
}

pub fn launched_on_own_console() -> bool {
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const INVALID_HANDLE_VALUE: isize = -1;
    unsafe {
        let mut owners = [0u32; 2];
        if GetConsoleProcessList(owners.as_mut_ptr(), 2) != 1 {
            return false;
        }
        let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
        if stdout == 0 || stdout == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut mode = 0u32;
        GetConsoleMode(stdout, &mut mode) != 0
    }
}

pub fn run(dir: PathBuf) -> Result<(), String> {
    let store = Store::open(dir.clone(), crate::protector()).map_err(|e| e.to_string())?;
    unsafe {
        let mut owners = [0u32; 2];
        if GetConsoleProcessList(owners.as_mut_ptr(), 2) == 1 {
            FreeConsole();
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if let Ok(already) = FindWindowW(CLASS, PCWSTR::null()) {
            show(already);
            return Ok(());
        }

        let icon = make_icon(GetSystemMetrics(SM_CXICON).max(32));
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            lpszClassName: CLASS,
            hIcon: icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err("the app window's class could not be registered".into());
        }
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("Sill-win"),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            scene::WIDTH,
            scene::HEIGHT,
            None,
            None,
            None,
            None,
        )
        .map_err(|e| format!("the app window could not open: {e}"))?;
        let dpi = GetDpiForWindow(window).max(96);
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: scene::WIDTH * dpi as i32 / 96,
            bottom: scene::HEIGHT * dpi as i32 / 96,
        };
        let _ = AdjustWindowRectExForDpi(&mut frame, STYLE, false, WINDOW_EX_STYLE(0), dpi);
        let _ = SetWindowPos(
            window,
            None,
            0,
            0,
            frame.right - frame.left,
            frame.bottom - frame.top,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let theme: &'static Theme = if light_theme() {
            &scene::LIGHT
        } else {
            &scene::DARK
        };
        title_bar(window, theme);

        let lan = settings::pick_lan(&settings::route_address().into_iter().collect::<Vec<_>>());
        let mut state = State::new(crate::app::load_settings(&dir), lan);
        state.set_off_console(super::is_off_console());
        state.set_log_path(
            dir.join(crate::app::HOST_LOG_FILE)
                .to_string_lossy()
                .into_owned(),
        );
        let saver = crate::app::SettingsWriter::new(dir.clone());
        let mut app = App {
            window,
            store,
            dir,
            scene: scene::build(&state, theme, None, None),
            state,
            drawn: None,
            theme,
            dpi,
            hover: None,
            focus: None,
            pressed: None,
            tracking: false,
            host: None,
            saver,
            started: Instant::now(),
            ticks: 0,
            icon,
            tip: String::new(),
            tray_ok: false,
            job: kill_on_close_job(),
            quit: false,
        };
        app.tip = app.tip_now();
        app.load_devices();
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Relaxed,
        );
        app.tray_ok = app.tray(NIM_ADD);
        APP.with(|cell| *cell.borrow_mut() = Some(app));
        with_app(App::refresh);

        let ticking = SetTimer(Some(window), TIMER, TICK_MS, None) != 0;
        let mut failed = (!ticking).then(|| "the app's timer could not start".to_string());
        if ticking {
            show(window);
            let mut message = MSG::default();
            loop {
                match GetMessageW(&mut message, None, 0, 0).0 {
                    0 => break,
                    -1 => {
                        failed = Some("the app's message loop failed".into());
                        break;
                    }
                    _ => {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        }

        if let Some(mut app) = APP.with(|cell| cell.borrow_mut().take()) {
            app.stop_for_good();
            if let Err(why) = app.saver.shutdown(&mut app.state, SAVE_FLUSH_WAIT) {
                if failed.is_none() {
                    failed = Some(why);
                }
            }
            let _ = DestroyIcon(app.icon);
        }
        if let Some(why) = failed {
            return Err(why);
        }
    }
    Ok(())
}
