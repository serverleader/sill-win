use panespan_core::hevc::AccessUnit;
use panespan_core::input::{Action, HitTest, Rect, WindowFacts};
use panespan_core::messages::{
    safe_label, AppInfo, CursorShape, LockState, Source, WindowCommandAction, WindowEntry,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) mod apps_launch;
pub mod audio;
pub mod audio_time;
pub(crate) mod capture_diag;
pub mod capture_worker;
pub(crate) mod encoder_adapter;
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod keyboard;
pub mod owned_catalog;
pub(crate) mod remote_input;
const ACTIVE_THUMBNAIL_INTERVAL: Duration = Duration::from_secs(2);
const INACTIVE_THUMBNAIL_INTERVAL: Duration = Duration::from_secs(6);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppIcon {
    pub bundle_id: String,
    pub png: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MonitorStop {
    pub key: String,
    pub effective_dpi: (u32, u32),
    pub name: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub primary: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaptureTarget {
    Window(u32),
    Monitor(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PointerSample {
    pub screen_x: i32,
    pub screen_y: i32,
    pub frame: Rect,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MonitorCaptureFacts {
    pub(crate) key: String,
    pub(crate) hmonitor: isize,
    pub(crate) effective_dpi: (u32, u32),
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) right: i32,
    pub(crate) bottom: i32,
    pub(crate) primary: bool,
}

impl MonitorCaptureFacts {
    pub(crate) fn size(&self) -> Option<(i32, i32)> {
        let width = self.right.checked_sub(self.left)?;
        let height = self.bottom.checked_sub(self.top)?;
        (width > 0 && height > 0).then_some((width, height))
    }
}

pub fn order_monitor_stops(mut stops: Vec<MonitorStop>) -> Vec<MonitorStop> {
    stops.sort_by(|a, b| (a.left, a.top, &a.key).cmp(&(b.left, b.top, &b.key)));
    if let Some(primary) = stops.iter().position(|stop| stop.primary) {
        stops.rotate_left(primary);
    }
    stops
}

pub fn clean_monitor_name(name: &str) -> String {
    let cleaned: String = name.chars().filter(|c| !c.is_control()).collect();
    cleaned
        .trim()
        .chars()
        .take(64)
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn selected_monitor<'a>(
    stops: &'a [MonitorStop],
    retained: Option<&str>,
) -> Option<&'a MonitorStop> {
    retained
        .and_then(|key| stops.iter().find(|stop| stop.key == key))
        .or_else(|| stops.iter().find(|stop| stop.primary))
}

#[derive(Clone)]
pub struct CatalogPermit {
    generation: Arc<AtomicU64>,
    epoch: u64,
}

impl CatalogPermit {
    pub fn new(generation: Arc<AtomicU64>) -> Self {
        let epoch = generation.load(std::sync::atomic::Ordering::SeqCst);
        Self { generation, epoch }
    }

    pub fn allowed(&self) -> bool {
        self.generation.load(std::sync::atomic::Ordering::SeqCst) == self.epoch
    }

    pub fn cancel(&self) {
        let _ = self.generation.compare_exchange(
            self.epoch,
            self.epoch.wrapping_add(1),
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        );
    }
}

#[derive(Default)]
pub(crate) struct ThumbnailSchedule {
    sent: HashMap<u32, (WindowEntry, Instant)>,
}

impl ThumbnailSchedule {
    pub(crate) fn due(
        &mut self,
        windows: &[WindowEntry],
        active: Source,
        now: Instant,
    ) -> Vec<u32> {
        let live: HashSet<u32> = windows.iter().map(|window| window.id).collect();
        self.sent.retain(|id, _| live.contains(id));
        let mut due: Vec<_> = windows
            .iter()
            .enumerate()
            .filter(|(_, window)| {
                let interval = if active == Source::Window(window.id) {
                    ACTIVE_THUMBNAIL_INTERVAL
                } else {
                    INACTIVE_THUMBNAIL_INTERVAL
                };
                self.sent.get(&window.id).is_none_or(|(last, sent)| {
                    last != *window || now.duration_since(*sent) >= interval
                })
            })
            .collect();
        due.sort_by_key(|(catalog_index, window)| {
            self.sent
                .get(&window.id)
                .filter(|(last, _)| last == *window)
                .map_or((false, now, *catalog_index), |(_, attempted)| {
                    (true, *attempted, *catalog_index)
                })
        });
        due.into_iter().map(|(_, window)| window.id).collect()
    }

    pub(crate) fn mark_attempt(&mut self, window: &WindowEntry, now: Instant) {
        self.sent.insert(window.id, (window.clone(), now));
    }

    pub(crate) fn reset(&mut self) {
        self.sent.clear();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppRecord {
    pub info: AppInfo,

    pub local_key: String,

    pub match_key: String,

    pub expected_exe: Option<String>,
}

pub(crate) fn normalize_apps_with_resolver<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a str, &'a str, Option<&'a str>)>,
    resolve_known_folder: impl Fn(apps_launch::GuidParts) -> Option<String>,
) -> Vec<AppRecord> {
    let mut by_id = BTreeMap::<String, AppRecord>::new();
    for (name, parsing_name, match_key, link_target) in entries {
        let name = safe_label(name, 120);
        if name.is_empty() || parsing_name.is_empty() || match_key.is_empty() {
            continue;
        }
        let Some(local_key) = apps_launch::resolve_apps_folder_target(parsing_name) else {
            continue;
        };
        let id = apps_launch::app_bundle_id(parsing_name);
        let expected_exe = apps_launch::resolve_expected_exe_path(
            parsing_name,
            match_key,
            link_target,
            &resolve_known_folder,
        );
        let candidate = AppRecord {
            info: AppInfo {
                name,
                bundle_id: id.clone(),
            },
            local_key,
            match_key: match_key.to_string(),
            expected_exe,
        };
        by_id
            .entry(id)
            .and_modify(|old| {
                let a = (
                    candidate.info.name.to_lowercase(),
                    candidate.info.name.as_str(),
                );
                let b = (old.info.name.to_lowercase(), old.info.name.as_str());
                if a < b {
                    *old = candidate.clone();
                }
            })
            .or_insert(candidate);
    }
    let mut apps: Vec<_> = by_id.into_values().collect();
    apps.sort_by(|a, b| {
        (a.info.name.to_lowercase(), a.info.bundle_id.as_str())
            .cmp(&(b.info.name.to_lowercase(), b.info.bundle_id.as_str()))
    });
    apps
}

pub(crate) fn retain_source_binding(explicit: bool, binding_valid: bool) -> bool {
    explicit || binding_valid
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct ClipboardSnapshot {
    pub image: Option<Vec<u8>>,
    pub sequence: u32,
    pub fingerprint: u64,
    pub remote_origin: bool,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowCopy {
    pub sequence: u64,
    pub text: String,
}

#[derive(Clone)]
#[allow(dead_code)]
pub struct ClipboardPermit {
    pub image_cap: usize,
    pub previous: Option<(u32, u64)>,
    process: Arc<AtomicBool>,
    session: Arc<AtomicBool>,
}

#[allow(dead_code)]
impl ClipboardPermit {
    pub fn new(process: Arc<AtomicBool>, session: Arc<AtomicBool>) -> Self {
        Self {
            process,
            session,
            image_cap: 0,
            previous: None,
        }
    }

    pub fn allowed(&self) -> bool {
        self.process.load(std::sync::atomic::Ordering::SeqCst)
            && self.session.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn cancel(&self) {
        self.session
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[derive(Clone)]
pub struct AppPermit {
    process: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    epoch: u64,
}

impl AppPermit {
    pub fn new(process: Arc<AtomicBool>, generation: Arc<AtomicU64>) -> Self {
        let epoch = generation.load(std::sync::atomic::Ordering::SeqCst);
        Self {
            process,
            generation,
            epoch,
        }
    }

    pub fn allowed(&self) -> bool {
        self.process.load(std::sync::atomic::Ordering::SeqCst)
            && self.generation.load(std::sync::atomic::Ordering::SeqCst) == self.epoch
    }

    pub fn cancel(&self) {
        let _ = self.generation.compare_exchange(
            self.epoch,
            self.epoch.wrapping_add(1),
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        );
    }
}

#[derive(Clone)]
pub struct WindowCommandPermit {
    live: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    epoch: u64,
}

impl WindowCommandPermit {
    pub fn new(live: Arc<AtomicBool>, generation: Arc<AtomicU64>) -> Self {
        let epoch = generation.load(std::sync::atomic::Ordering::SeqCst);
        Self {
            live,
            generation,
            epoch,
        }
    }

    pub fn allowed(&self) -> bool {
        self.live.load(std::sync::atomic::Ordering::SeqCst)
            && self.generation.load(std::sync::atomic::Ordering::SeqCst) == self.epoch
    }

    pub fn cancel(&self) {
        let _ = self.generation.compare_exchange(
            self.epoch,
            self.epoch.wrapping_add(1),
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        );
    }

    pub fn retire_session(&self) {
        self.live.store(false, std::sync::atomic::Ordering::SeqCst);
        self.cancel();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupportedWindowCommand {
    Close,
    Minimize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum WindowCommandOutcome {
    Done,
    NoAnswer,
    Refused,
}

pub fn supported_window_command(action: WindowCommandAction) -> Option<SupportedWindowCommand> {
    match action {
        WindowCommandAction::Close => Some(SupportedWindowCommand::Close),
        WindowCommandAction::Minimize => Some(SupportedWindowCommand::Minimize),
        WindowCommandAction::FullScreen => None,
    }
}

pub(crate) fn wait_for_clipboard_write<T>(
    response: std::sync::mpsc::Receiver<Result<T, String>>,
    timeout: std::time::Duration,
    cancellation: ClipboardPermit,
) -> Result<T, String> {
    match response.recv_timeout(timeout) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("clipboard write: worker disconnected".into())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            cancellation.cancel();
            let _ = response.recv();
            Err("clipboard write: timed out and was retired".into())
        }
    }
}

pub(crate) fn wait_for_app_effect<T>(
    response: std::sync::mpsc::Receiver<Result<T, String>>,
    timeout: std::time::Duration,
    cancellation: AppPermit,
) -> Result<T, String> {
    match response.recv_timeout(timeout) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("app effect worker disconnected".into())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            cancellation.cancel();
            let _ = response.recv();
            Err("app effect timed out and was retired".into())
        }
    }
}

#[cfg(windows)]
#[path = "windows/monitors.rs"]
pub(crate) mod monitor_topology;
pub mod synthetic;
#[cfg(windows)]
pub mod windows;

pub trait VideoSink: Send + Sync {
    fn allowed(&self) -> bool {
        true
    }
    fn frame(&self, unit: AccessUnit, blank: bool);

    fn is_finished(&self) -> bool {
        false
    }

    fn stop_reason(&self) -> Option<capture_diag::SinkStopReason> {
        None
    }

    fn retirement(&self) -> Option<capture_diag::CaptureRetirement> {
        self.stop_reason()
            .and_then(capture_diag::SinkStopReason::retirement)
    }

    fn finished(&self);
}

pub trait VideoStream: Send {
    fn stopped(&self) -> bool {
        false
    }
    fn request_keyframe(&self);

    fn set_blank(&self, blank: bool);
    fn size(&self) -> (u32, u32);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FitRecord {
    pub original: Rect,

    pub set: Rect,

    pub asked: (i32, i32),

    pub moved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FitOutcome {
    Unchanged,
    FullScreen,
    NotAnswering,

    Refused,
    Fitted {
        before: Rect,

        after: Rect,
        asked: (i32, i32),

        points: Option<(i32, i32)>,
        dpi: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreOutcome {
    Gone,
    NotAnswering,
    FullScreen,

    Resized,
    Home,
    Restored,
    Failed,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub trait FitTarget {
    fn bound(&self) -> bool;

    fn same_window(&self) -> bool;
    fn answering(&self) -> bool;
    fn frame(&self) -> Option<Rect>;

    fn content(&self) -> Option<(i32, i32)>;
    fn dpi(&self) -> Option<u32>;
    fn full_screen(&self) -> bool;

    fn area(&self, around: Rect) -> Option<Rect>;

    fn put(&self, frame: Rect) -> bool;
}

const FIT_TOLERANCE: f64 = 2.0;

#[cfg_attr(not(windows), allow(dead_code))]
fn fit_tolerance(dpi: u32) -> i32 {
    (FIT_TOLERANCE * f64::from(dpi) / 96.0).round() as i32
}

fn near(a: (i32, i32), b: (i32, i32), tolerance: i32) -> bool {
    a.0.abs_diff(b.0) <= tolerance.unsigned_abs() && a.1.abs_diff(b.1) <= tolerance.unsigned_abs()
}

fn size(r: Rect) -> (i32, i32) {
    (r.width, r.height)
}

fn origin(r: Rect) -> (i32, i32) {
    (r.left, r.top)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn keep(frame: Rect, area: Option<Rect>) -> Rect {
    let Some(area) = area else {
        return frame;
    };
    let hold = |at: i32, length: i32, start: i32, room: i32| {
        at.min(start.saturating_add(room).saturating_sub(length))
            .max(start)
    };
    Rect {
        left: hold(frame.left, frame.width, area.left, area.width),
        top: hold(frame.top, frame.height, area.top, area.height),
        ..frame
    }
}

impl FitRecord {
    pub fn fitted(
        previous: Option<Self>,
        before: Rect,
        after: Rect,
        asked: (i32, i32),
        dpi: u32,
    ) -> Self {
        match previous {
            None => Self {
                original: before,
                set: after,
                asked,
                moved: false,
            },
            Some(old) => Self {
                moved: old.moved || old.moved_since(before, fit_tolerance(dpi)),
                original: old.original,
                set: after,
                asked,
            },
        }
    }

    fn moved_since(&self, now: Rect, tolerance: i32) -> bool {
        if near(size(now), size(self.set), tolerance) || near(size(now), self.asked, tolerance) {
            return !near(origin(now), origin(self.set), tolerance);
        }
        let shifted = |from: (i32, i32)| {
            let went = |near: i32, far: i32| {
                near.abs() > tolerance && far.abs() > tolerance && (near > 0) == (far > 0)
            };
            let left = now.left - self.set.left;
            let top = now.top - self.set.top;
            went(left, left + now.width - from.0) || went(top, top + now.height - from.1)
        };
        shifted(size(self.set)) && shifted(self.asked)
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn decide(
        &self,
        current: Rect,
        full_screen: bool,
        area: Option<Rect>,
        tolerance: i32,
    ) -> Result<Rect, RestoreOutcome> {
        let same = |a: Rect, b: Rect| {
            near(origin(a), origin(b), tolerance) && near(size(a), size(b), tolerance)
        };
        if full_screen {
            return Err(RestoreOutcome::FullScreen);
        }
        if same(current, self.original) {
            let pending = !near(self.asked, size(self.original), tolerance)
                && near(size(self.set), size(self.original), tolerance);
            return if pending {
                Ok(self.original)
            } else {
                Err(RestoreOutcome::Home)
            };
        }
        if !near(size(current), size(self.set), tolerance)
            && !near(size(current), self.asked, tolerance)
        {
            return Err(RestoreOutcome::Resized);
        }
        if !self.moved && near(origin(current), origin(self.set), tolerance) {
            return Ok(self.original);
        }
        let target = keep(
            Rect {
                left: current.left,
                top: current.top,
                ..self.original
            },
            area,
        );
        if same(target, current) {
            Err(RestoreOutcome::Home)
        } else {
            Ok(target)
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn fit_target(
    target: &dyn FitTarget,
    points: (f64, f64),
    permit: &WindowCommandPermit,
) -> Result<FitOutcome, String> {
    let allowed = || permit.allowed() && target.bound();
    if !allowed() {
        return Err("window fit denied".into());
    }
    if target.full_screen() {
        return Ok(FitOutcome::FullScreen);
    }
    let dpi = target.dpi().ok_or("window DPI is unavailable")?;
    let scale = f64::from(dpi) / 96.0;
    let content = target.content().ok_or("window size is unavailable")?;
    let before = target.frame().ok_or("window frame is unavailable")?;
    let close = |pixels: i32, points: f64| (f64::from(pixels) / scale - points).abs();
    if close(content.0, points.0) <= FIT_TOLERANCE && close(content.1, points.1) <= FIT_TOLERANCE {
        return Ok(FitOutcome::Unchanged);
    }
    if !target.answering() {
        return Ok(FitOutcome::NotAnswering);
    }
    let pixels = |points: f64| (points * scale).round().max(1.0) as i32;

    let asked = (
        pixels(points.0).saturating_add(before.width - content.0),
        pixels(points.1).saturating_add(before.height - content.1),
    );
    let wanted = Rect {
        width: asked.0,
        height: asked.1,
        ..before
    };
    let area = target.area(before);
    let to = keep(wanted, area);
    if !allowed() || target.full_screen() {
        return Err("window fit target changed".into());
    }
    if !target.put(to) {
        return Ok(FitOutcome::Refused);
    }

    let mut after = target.frame().unwrap_or(Rect {
        width: before.width,
        height: before.height,
        ..to
    });
    let settled = if near(size(after), size(before), fit_tolerance(dpi)) {
        before
    } else {
        keep(after, area)
    };
    if origin(settled) != origin(after)
        && allowed()
        && target.put(Rect {
            width: after.width,
            height: after.height,
            ..settled
        })
    {
        after = target.frame().unwrap_or(settled);
    }
    let points = target.content().map(|(width, height)| {
        let points = |pixels: i32| (f64::from(pixels) / scale).round() as i32;
        (points(width), points(height))
    });
    Ok(FitOutcome::Fitted {
        before,
        after,
        asked,
        points,
        dpi,
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn restore_target(target: &dyn FitTarget, record: &FitRecord) -> RestoreOutcome {
    if !target.same_window() {
        return RestoreOutcome::Gone;
    }
    if !target.answering() {
        return RestoreOutcome::NotAnswering;
    }
    let Some(current) = target.frame() else {
        return RestoreOutcome::NotAnswering;
    };
    let tolerance = fit_tolerance(target.dpi().unwrap_or(96));
    let area = target.area(current);
    match record.decide(current, target.full_screen(), area, tolerance) {
        Err(outcome) => outcome,
        Ok(_) if !target.same_window() => RestoreOutcome::Gone,
        Ok(frame) if target.put(frame) => RestoreOutcome::Restored,
        Ok(_) => RestoreOutcome::Failed,
    }
}

pub struct DenyAllHitTest;
impl HitTest for DenyAllHitTest {
    fn target_at(&self, _: i32, _: i32) -> bool {
        false
    }
}

pub trait ThumbnailJob: Send {
    fn try_result(&mut self) -> Option<Result<Option<Vec<u8>>, String>>;

    fn cancel(&mut self);
}

pub const WINDOW_CLIPBOARD_BRIDGE: bool = false;

#[cfg_attr(not(windows), allow(dead_code))]
pub const WTS_PROTOCOL_TYPE_RDP: u16 = 2;

#[cfg_attr(not(windows), allow(dead_code))]
pub const NO_ACTIVE_CONSOLE_SESSION: u32 = 0xFFFF_FFFF;

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionFacts {
    pub session_id: Option<u32>,

    pub active_console_session_id: u32,

    pub session_active: Option<bool>,

    pub session_unlocked: Option<bool>,

    pub protocol_type: Option<u16>,

    pub default_input_desktop: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn evaluate_session_state(facts: SessionFacts, allow_rdp: bool) -> LockState {
    let Some(session) = facts.session_id else {
        return LockState::Locked;
    };
    let on_console = facts.active_console_session_id != NO_ACTIVE_CONSOLE_SESSION
        && facts.active_console_session_id == session;
    if !allow_rdp {
        if !on_console {
            return LockState::OffConsole;
        }
        if session == 0 {
            return LockState::Locked;
        }
        if facts.session_unlocked == Some(true) && facts.default_input_desktop {
            return LockState::Unlocked;
        }
        return LockState::Locked;
    }
    if session == 0 {
        return LockState::Locked;
    }
    if on_console {
        return if facts.session_active == Some(true)
            && facts.session_unlocked == Some(true)
            && facts.default_input_desktop
        {
            LockState::Unlocked
        } else {
            LockState::Locked
        };
    }
    if facts.session_active == Some(true)
        && facts.session_unlocked == Some(true)
        && facts.protocol_type == Some(WTS_PROTOCOL_TYPE_RDP)
        && facts.default_input_desktop
    {
        LockState::Unlocked
    } else {
        LockState::Locked
    }
}

pub trait Platform: Send + Sync + 'static {
    fn supports_stream_settings(&self) -> bool {
        false
    }

    fn stop_capture_on_lock(&self) -> bool {
        false
    }

    fn supports_control(&self) -> bool {
        false
    }

    fn keyboard_available(&self) -> bool {
        false
    }

    fn supports_remote_control(&self) -> bool {
        false
    }

    fn remote_control_available(&self) -> bool {
        false
    }

    fn audio_pipeline_verified(&self) -> bool {
        false
    }

    #[allow(dead_code)]
    fn prepare_audio_for(&self, _id: u32) -> Result<Box<dyn audio::Backend>, audio::Error> {
        Err(audio::Error::Disabled)
    }
    fn host_name(&self) -> String;

    fn windows(&self) -> Vec<WindowEntry>;

    fn window_suspended(&self, _id: u32) -> bool {
        false
    }

    fn target_for(&self, id: u32) -> Option<WindowEntry> {
        self.windows().into_iter().find(|w| w.id == id)
    }

    fn desktop_available(&self) -> bool {
        false
    }

    fn monitors(&self) -> Vec<MonitorStop> {
        Vec::new()
    }

    fn lock_state(&self) -> LockState;
    fn lock_workstation(&self) {}
    fn set_privacy_darken(&self, _active: bool) -> Result<(), String> {
        Err("Display darkening unavailable".into())
    }
    fn privacy_local_input(&self) -> bool {
        false
    }

    fn facts(&self, window_id: u32) -> Option<WindowFacts>;
    fn hit_test(&self, window_id: u32) -> Box<dyn HitTest + '_>;

    fn inject_bound(&self, _window_id: u32, _actions: &[Action]) -> bool {
        false
    }

    fn monitor_bounds(&self, _key: &str) -> Option<Rect> {
        None
    }

    fn focus_window_for_remote(&self, _window_id: u32) -> bool {
        false
    }

    fn inject_remote(
        &self,
        _target: Option<&CaptureTarget>,
        _actions: &[Action],
        _held: &mut remote_input::RemoteHeld,
        _auth: &dyn Fn(bool) -> bool,
    ) -> bool {
        false
    }

    fn release_remote(&self, _held: &mut remote_input::RemoteHeld) -> bool {
        false
    }

    fn supports_pinch_and_rotate(&self) -> bool {
        false
    }
    fn check_pen_focus(&self, _session: &Arc<AtomicBool>) {}
    fn cancel_pen(&self, _session: &Arc<AtomicBool>) {}
    fn supports_pen(&self) -> bool {
        false
    }
    fn send_pen(
        &self,
        _session: &Arc<AtomicBool>,
        _window_id: u32,
        _pen: &panespan_core::pen::PenInput,
    ) -> bool {
        false
    }

    fn clipboard_images_enabled(&self) -> bool {
        false
    }
    fn clipboard_available(&self) -> bool {
        false
    }

    fn read_clipboard(
        &self,
        _permit: ClipboardPermit,
    ) -> Result<Option<ClipboardSnapshot>, String> {
        Err("clipboard backend unavailable".into())
    }
    fn write_clipboard_image(
        &self,
        _bytes: &[u8],
        _permit: ClipboardPermit,
    ) -> Result<ClipboardSnapshot, String> {
        Err("clipboard images unavailable".into())
    }
    fn write_clipboard(
        &self,
        _text: &str,
        _permit: ClipboardPermit,
    ) -> Result<ClipboardSnapshot, String> {
        Err("clipboard backend unavailable".into())
    }

    fn window_clipboard_available(&self) -> bool {
        false
    }

    fn window_copy_sequence(&self) -> u64 {
        0
    }

    fn window_copy(&self, _window_id: u32, _after: u64) -> Result<Option<WindowCopy>, String> {
        Err("selected-window clipboard bridge unavailable".into())
    }

    fn deliver_window_text(
        &self,
        _window_id: u32,
        _text: &str,
        _permit: ClipboardPermit,
    ) -> Result<(), String> {
        Err("selected-window clipboard bridge unavailable".into())
    }
    fn apps_available(&self) -> bool {
        false
    }
    fn apps(&self) -> Result<Vec<AppInfo>, String> {
        Err("apps backend unavailable".into())
    }
    fn app_icons(&self) -> Result<Vec<AppIcon>, String> {
        Ok(Vec::new())
    }

    fn app_updated_dates(&self) -> (std::collections::BTreeMap<String, f64>, Vec<String>) {
        (std::collections::BTreeMap::new(), Vec::new())
    }
    fn start_thumbnail(
        &self,
        _window_id: u32,
        _permit: CatalogPermit,
    ) -> Result<Box<dyn ThumbnailJob>, String> {
        Err("thumbnail backend unavailable".into())
    }

    fn launch_app(&self, _bundle_id: &str, _permit: AppPermit) -> Result<u32, String> {
        Err("apps backend unavailable".into())
    }
    fn window_command(
        &self,
        _window_id: u32,
        _command: SupportedWindowCommand,
        _permit: WindowCommandPermit,
    ) -> Result<WindowCommandOutcome, String> {
        Err("window commands unavailable".into())
    }

    fn fit_window(
        &self,
        _window_id: u32,
        _points: (f64, f64),
        _permit: WindowCommandPermit,
    ) -> Result<FitOutcome, String> {
        Err("window sizing unavailable".into())
    }

    fn restore_window(&self, _window_id: u32, _record: &FitRecord) -> RestoreOutcome {
        RestoreOutcome::Gone
    }

    fn cursor_shape(&self, _target: &CaptureTarget) -> Result<Option<CursorShape>, String> {
        Ok(None)
    }

    fn pointer_sample(&self, _target: &CaptureTarget) -> Result<Option<PointerSample>, String> {
        Ok(None)
    }

    fn start_video_scaled(
        &self,
        target: CaptureTarget,
        fps: u32,
        bitrate: u32,
        scale: u32,
        sink: Arc<dyn VideoSink>,
    ) -> Result<Box<dyn VideoStream>, String> {
        if scale != 1 {
            return Err("capture scaling unavailable".into());
        }
        self.start_video(target, fps, bitrate, sink)
    }
    fn start_video(
        &self,
        target: CaptureTarget,
        fps: u32,
        bitrate: u32,
        sink: Arc<dyn VideoSink>,
    ) -> Result<Box<dyn VideoStream>, String>;
}

#[cfg(windows)]
fn checked_capture_step<T, E>(
    stop: &std::sync::atomic::AtomicBool,
    eligible: impl Fn() -> bool,
    unavailable: impl Fn() -> E,
    operation: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let check = || {
        if !stop.load(std::sync::atomic::Ordering::SeqCst) && eligible() {
            Ok(())
        } else {
            Err(unavailable())
        }
    };
    check()?;
    let value = operation()?;
    check()?;
    Ok(value)
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct CaptureTextureLayout {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    bgra: bool,
    sample_count: u32,
    sample_quality: u32,
}

#[cfg(windows)]
fn capture_texture_copy_compatible(
    requested_width: u32,
    requested_height: u32,
    texture: CaptureTextureLayout,
) -> bool {
    requested_width > 0
        && requested_height > 0
        && requested_width <= texture.width
        && requested_height <= texture.height
        && texture.mip_levels == 1
        && texture.array_size == 1
        && texture.bgra
        && texture.sample_count == 1
        && texture.sample_quality == 0
}
