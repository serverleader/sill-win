use super::remote_input::{deliver_tracked, flush_held, RemoteEvent, RemoteHeld, RemoteTarget};
use super::{CaptureTarget, MonitorStop, Platform, PointerSample, VideoSink, VideoStream};
use panespan_core::hevc::{convert, nal_type, split_annex_b, AccessUnit, NAL_AUD};
use panespan_core::input::{Action, HitTest, Rect, WindowFacts};
use panespan_core::messages::{CursorShape, LockState, WindowEntry};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const WINDOW_ID: u32 = 4242;
const SECOND_WINDOW_ID: u32 = 4243;
const CURSOR_PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture cursor";

pub struct Synthetic {
    pub video: PathBuf,
    second_video: Option<PathBuf>,
    pub blank: PathBuf,
    pub control: PathBuf,
    pub input_log: PathBuf,
    log_lock: Mutex<()>,
    still_after: Option<f64>,
    print_input: bool,
    monitors: Vec<MonitorStop>,
    remote_control: bool,
    allow_rdp: bool,
}

pub fn still_after(raw: Option<&str>) -> Option<f64> {
    raw?.parse().ok().filter(|seconds| *seconds >= 0.0)
}

fn still_line(seconds: f64) -> String {
    let decimal = seconds == 0.0 || (1e-4..=(1u64 << 54) as f64).contains(&seconds);
    let shown = if decimal {
        let plain = seconds.to_string();
        let whole = !plain.contains('.');
        plain + if whole { ".0" } else { "" }
    } else {
        let e = format!("{seconds:e}");
        match e.split_once('e') {
            Some((digits, exponent)) => {
                let sign = if exponent.starts_with('-') { '-' } else { '+' };
                format!("{digits}e{sign}{:0>2}", exponent.trim_start_matches('-'))
            }
            None => e,
        }
    };
    format!("Synthetic capture: still from {shown} s on (SILL_TEST_STILL_AFTER)")
}

fn input_line(action: &Action) -> String {
    let way = |down: &bool| if *down { "down" } else { "up" };
    let what = match action {
        Action::Rotate { x, y, degrees, .. } => format!("rotate {degrees} at {x},{y}"),
        Action::Zoom { x, y, delta } => format!("zoom {delta} at {x},{y}"),
        Action::MoveTo { x, y } => format!("pointer move at {x},{y}"),
        Action::Button { left, down } => {
            let button = if *left { "left" } else { "right" };
            format!("{button} mouse {}", way(down))
        }
        Action::MiddleButton { down } => format!("middle mouse {}", way(down)),
        Action::Wheel {
            vertical,
            horizontal,
        } => format!("scroll dy {vertical} dx {horizontal}, wheel"),
        Action::Vk { vk, down } => format!("key {vk} {}", way(down)),
        Action::Unicode(unit) => format!("text unit U+{unit:04X}"),
    };
    format!("Test input: {what}")
}

impl Synthetic {
    pub fn new(video: PathBuf, blank: PathBuf, control: PathBuf, input_log: PathBuf) -> Self {
        let second = video.with_extension("second.hevc");
        Synthetic {
            second_video: second.is_file().then_some(second),
            video,
            blank,
            control,
            input_log,
            log_lock: Mutex::new(()),
            still_after: None,
            print_input: false,
            monitors: Vec::new(),
            remote_control: false,
            allow_rdp: false,
        }
    }

    fn virtual_desktop_bounds(&self) -> Rect {
        if self.monitors.is_empty() {
            return Rect {
                left: 0,
                top: 0,
                width: 320,
                height: 240,
            };
        }
        let left = self.monitors.iter().map(|m| m.left).min().unwrap_or(0);
        let top = self.monitors.iter().map(|m| m.top).min().unwrap_or(0);
        let right = self.monitors.iter().map(|m| m.right).max().unwrap_or(left);
        let bottom = self.monitors.iter().map(|m| m.bottom).max().unwrap_or(top);
        Rect {
            left,
            top,
            width: right.saturating_sub(left),
            height: bottom.saturating_sub(top),
        }
    }

    pub fn still_after(self, still_after: Option<f64>) -> Self {
        Synthetic {
            still_after,
            ..self
        }
    }

    pub fn printing_input(self, print_input: bool) -> Self {
        Synthetic {
            print_input,
            ..self
        }
    }

    pub fn allowing_rdp(self, allow_rdp: bool) -> Self {
        Synthetic { allow_rdp, ..self }
    }

    fn control(&self) -> HashMap<String, String> {
        fs::read_to_string(&self.control)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                l.split_once('=')
                    .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            })
            .collect()
    }

    fn flag(&self, key: &str, default: bool) -> bool {
        self.control().get(key).map_or(default, |v| v == "1")
    }

    fn console_with_policy(control: &HashMap<String, String>, allow_rdp: bool) -> LockState {
        match control.get("lock").map(String::as_str) {
            None | Some("none") => LockState::Unlocked,
            Some("off") => {
                if allow_rdp {
                    LockState::Unlocked
                } else {
                    LockState::OffConsole
                }
            }
            _ => LockState::Locked,
        }
    }

    fn console(&self, control: &HashMap<String, String>) -> LockState {
        Self::console_with_policy(control, self.allow_rdp)
    }

    fn window_present(&self, window_id: u32, control: &HashMap<String, String>) -> bool {
        let gone = match window_id {
            WINDOW_ID => "gone",
            SECOND_WINDOW_ID if self.second_video.is_some() => "gone2",
            _ => return false,
        };
        !control.get(gone).is_some_and(|value| value == "1")
    }
}

fn access_units(path: &PathBuf) -> Result<Vec<AccessUnit>, String> {
    let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut units: Vec<Vec<u8>> = Vec::new();
    for nal in split_annex_b(&data) {
        if nal_type(nal) == Some(NAL_AUD) || units.is_empty() {
            units.push(Vec::new());
        }
        let unit = units.last_mut().expect("just pushed");
        unit.extend_from_slice(&[0, 0, 0, 1]);
        unit.extend_from_slice(nal);
    }
    Ok(units
        .iter()
        .map(|u| convert(u))
        .filter(|u| !u.payload.is_empty())
        .collect())
}

struct Replay {
    worker: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    blank: Arc<AtomicBool>,
    key: Arc<AtomicBool>,
}

impl VideoStream for Replay {
    fn request_keyframe(&self) {
        self.key.store(true, Ordering::SeqCst);
    }
    fn set_blank(&self, blank: bool) {
        self.blank.store(blank, Ordering::SeqCst);
        self.key.store(true, Ordering::SeqCst);
    }
    fn size(&self) -> (u32, u32) {
        (320, 240)
    }
}

impl Drop for Replay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

struct Hit(bool);

impl HitTest for Hit {
    fn target_at(&self, _: i32, _: i32) -> bool {
        self.0
    }
}

struct SyntheticRemote<'a> {
    synthetic: &'a Synthetic,
    target: Option<&'a CaptureTarget>,
    label: String,
}

impl RemoteTarget for SyntheticRemote<'_> {
    fn allowed(&self, release_only: bool) -> bool {
        let control = self.synthetic.control();

        if Synthetic::console_with_policy(&control, false) != LockState::Unlocked {
            return false;
        }
        if release_only {
            return true;
        }
        match self.target {
            Some(CaptureTarget::Window(id)) => self.synthetic.window_present(*id, &control),
            Some(CaptureTarget::Monitor(key)) => {
                !control.get("monitors_gone").is_some_and(|v| v == "1")
                    && self.synthetic.monitors.iter().any(|m| m.key == *key)
            }
            None => false,
        }
    }

    fn virtual_desktop(&self) -> Option<Rect> {
        Some(self.synthetic.virtual_desktop_bounds())
    }

    fn send(&self, event: RemoteEvent) -> bool {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.synthetic.input_log)
            .and_then(|mut f| writeln!(f, "remote_event {} {event:?}", self.label))
            .is_ok()
    }
}

impl Platform for Synthetic {
    fn supports_control(&self) -> bool {
        true
    }
    fn supports_remote_control(&self) -> bool {
        self.remote_control
    }
    fn desktop_available(&self) -> bool {
        !self.monitors.is_empty()
    }
    fn monitors(&self) -> Vec<MonitorStop> {
        if self.monitors.is_empty() || self.lock_state() != LockState::Unlocked {
            return Vec::new();
        }
        let control = self.control();
        if control.get("monitors_gone").is_some_and(|v| v == "1") {
            return Vec::new();
        }
        self.monitors.clone()
    }
    fn monitor_bounds(&self, key: &str) -> Option<Rect> {
        let stop = self.monitors().into_iter().find(|m| m.key == key)?;
        let width = stop.right.checked_sub(stop.left).filter(|&w| w > 0)?;
        let height = stop.bottom.checked_sub(stop.top).filter(|&h| h > 0)?;
        Some(Rect {
            left: stop.left,
            top: stop.top,
            width,
            height,
        })
    }
    fn focus_window_for_remote(&self, window_id: u32) -> bool {
        if !self.remote_control || self.lock_state() != LockState::Unlocked {
            return false;
        }
        let control = self.control();
        if !self.window_present(window_id, &control) {
            return false;
        }
        if control.get("can_focus").is_some_and(|v| v == "0") {
            return false;
        }
        let key = if window_id == WINDOW_ID {
            "foreground"
        } else {
            "foreground2"
        };
        let mut lines: Vec<String> = fs::read_to_string(&self.control)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim_start().starts_with(&format!("{key}=")))
            .map(str::to_string)
            .collect();
        lines.push(format!("{key}=1"));
        fs::write(&self.control, lines.join("\n") + "\n").is_ok()
    }
    fn host_name(&self) -> String {
        "PaneSpan Fixture".into()
    }

    fn windows(&self) -> Vec<WindowEntry> {
        let control = self.control();
        if self.console(&control) != LockState::Unlocked {
            return Vec::new();
        }
        let mut entries = Vec::new();
        for (id, title) in [
            (WINDOW_ID, "Fixture window"),
            (SECOND_WINDOW_ID, "Second fixture window"),
        ] {
            if !self.window_present(id, &control) {
                continue;
            }
            entries.push(WindowEntry {
                id,
                title: title.into(),
                app_name: "Fixture".into(),
                bundle_id: "panespan.fixture".into(),
                width: 320,
                height: 240,
            });
        }
        entries
    }

    fn lock_state(&self) -> LockState {
        self.console(&self.control())
    }

    fn facts(&self, window_id: u32) -> Option<WindowFacts> {
        self.windows().into_iter().find(|w| w.id == window_id)?;
        Some(WindowFacts {
            same_window: true,
            visible: true,
            minimized: false,
            foreground: self.flag(
                if window_id == WINDOW_ID {
                    "foreground"
                } else {
                    "foreground2"
                },
                true,
            ),
            session_active: self.lock_state() == LockState::Unlocked,
            elevated: false,
            rect: Rect {
                left: 0,
                top: 0,
                width: 320,
                height: 240,
            },
        })
    }

    fn hit_test(&self, window_id: u32) -> Box<dyn HitTest + '_> {
        let hit = self.windows().iter().any(|w| w.id == window_id)
            && !self.flag(
                if window_id == WINDOW_ID {
                    "covered"
                } else {
                    "covered2"
                },
                false,
            );
        Box::new(Hit(hit))
    }

    fn supports_pen(&self) -> bool {
        self.supports_control()
    }
    fn supports_pinch_and_rotate(&self) -> bool {
        self.supports_control()
    }
    fn send_pen(
        &self,
        _session: &Arc<std::sync::atomic::AtomicBool>,
        id: u32,
        pen: &panespan_core::pen::PenInput,
    ) -> bool {
        let _guard = self.log_lock.lock().unwrap_or_else(|e| e.into_inner());
        let control = self.control();
        if !self.window_present(id, &control) || self.console(&control) != LockState::Unlocked {
            return false;
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.input_log)
            .and_then(|mut log| writeln!(log, "window={id} pen {}", serde_json::to_string(pen)?))
            .is_ok()
    }
    fn inject_bound(&self, window_id: u32, actions: &[Action]) -> bool {
        let _guard = self.log_lock.lock().unwrap_or_else(|e| e.into_inner());
        let control = self.control();
        if !self.window_present(window_id, &control) {
            return false;
        }

        if self.console(&control) != LockState::Unlocked
            && !actions.iter().all(|a| {
                matches!(
                    a,
                    Action::Vk { down: false, .. }
                        | Action::Button { down: false, .. }
                        | Action::MiddleButton { down: false }
                )
            })
        {
            return false;
        }
        let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.input_log)
        else {
            return false;
        };
        actions.iter().all(|a| {
            let taken = writeln!(f, "window={window_id} {a:?}").is_ok();
            if taken && self.print_input {
                let _ = writeln!(io::stdout(), "{}", input_line(a));
            }
            taken
        })
    }

    fn inject_remote(
        &self,
        target: Option<&CaptureTarget>,
        actions: &[Action],
        held: &mut RemoteHeld,
        auth: &dyn Fn(bool) -> bool,
    ) -> bool {
        if !self.remote_control {
            return false;
        }
        let _guard = self.log_lock.lock().unwrap_or_else(|e| e.into_inner());
        let label = match target {
            Some(CaptureTarget::Window(id)) => format!("window={id}"),
            Some(CaptureTarget::Monitor(key)) => format!("monitor={key}"),
            None => "none".into(),
        };
        let sink = SyntheticRemote {
            synthetic: self,
            target,
            label: label.clone(),
        };
        if !deliver_tracked(self.remote_control, &sink, actions, held, auth) {
            return false;
        }
        let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.input_log)
        else {
            return false;
        };
        actions
            .iter()
            .all(|a| writeln!(f, "remote {label} {a:?}").is_ok())
    }

    fn release_remote(&self, held: &mut RemoteHeld) -> bool {
        if !self.remote_control {
            return false;
        }
        let _guard = self.log_lock.lock().unwrap_or_else(|e| e.into_inner());
        let sink = SyntheticRemote {
            synthetic: self,
            target: None,
            label: "release".into(),
        };
        flush_held(self.remote_control, &sink, held)
    }

    fn cursor_shape(&self, target: &CaptureTarget) -> Result<Option<CursorShape>, String> {
        let control = self.control();
        if self.console(&control) != LockState::Unlocked {
            return Ok(None);
        }
        match target {
            CaptureTarget::Window(window_id) => {
                if !self.window_present(*window_id, &control) {
                    return Ok(None);
                }
            }
            CaptureTarget::Monitor(key) => {
                if control.get("monitors_gone").is_some_and(|v| v == "1")
                    || !self.monitors.iter().any(|m| m.key == *key)
                {
                    return Ok(None);
                }
            }
        }
        let geometry = match control.get("cursor").map(String::as_str) {
            None | Some("none") => return Ok(None),
            Some("2") => (4.0, 6.0, 24.0, 32.0),
            Some("1") => (1.0, 2.0, 16.0, 24.0),
            Some(_) => return Err("unknown fixture cursor".into()),
        };
        CursorShape::new(
            geometry.0,
            geometry.1,
            geometry.2,
            geometry.3,
            CURSOR_PNG.to_vec(),
        )
        .map(|mut shape| {
            shape.standard = control.get("cursor").is_some_and(|v| v == "1");
            Some(shape)
        })
        .ok_or_else(|| "invalid fixture cursor".into())
    }

    fn pointer_sample(&self, target: &CaptureTarget) -> Result<Option<PointerSample>, String> {
        let control = self.control();
        if self.console(&control) != LockState::Unlocked {
            return Ok(None);
        }
        let frame = match target {
            CaptureTarget::Window(window_id) => {
                if !self.window_present(*window_id, &control) {
                    return Ok(None);
                }
                Rect {
                    left: 0,
                    top: 0,
                    width: 320,
                    height: 240,
                }
            }
            CaptureTarget::Monitor(key) => {
                let Some(rect) = self.monitor_bounds(key) else {
                    return Ok(None);
                };
                rect
            }
        };
        let (screen_x, screen_y) = match control.get("pointer").map(String::as_str) {
            None | Some("none") => return Ok(None),
            Some("inside") => (frame.left + frame.width / 4, frame.top + frame.height / 4),
            Some("outside") => (frame.left + frame.width, frame.top + frame.height),
            Some(pair) => {
                let Some((x, y)) = pair.split_once(',') else {
                    return Err("unknown fixture pointer".into());
                };
                let (Ok(x), Ok(y)) = (x.trim().parse::<i32>(), y.trim().parse::<i32>()) else {
                    return Err("unknown fixture pointer".into());
                };
                (x, y)
            }
        };
        Ok(Some(PointerSample {
            screen_x,
            screen_y,
            frame,
        }))
    }

    fn start_video(
        &self,
        target: CaptureTarget,
        fps: u32,
        _bitrate: u32,
        sink: Arc<dyn VideoSink>,
    ) -> Result<Box<dyn VideoStream>, String> {
        let video = match &target {
            CaptureTarget::Window(WINDOW_ID) => &self.video,
            CaptureTarget::Window(SECOND_WINDOW_ID) => {
                self.second_video.as_ref().ok_or("no second source")?
            }
            CaptureTarget::Monitor(key) if self.monitor_bounds(key).is_some() => &self.video,
            _ => return Err("unknown fixture source".into()),
        };
        let units = access_units(video)?;
        let blank_units = access_units(&self.blank)?;
        let keys: Vec<usize> = units
            .iter()
            .enumerate()
            .filter(|(_, u)| u.is_keyframe)
            .map(|(i, _)| i)
            .collect();
        let first = *keys.first().ok_or("the fixture has no keyframe")?;
        let black = blank_units
            .into_iter()
            .find(|u| u.is_keyframe)
            .ok_or("the blank fixture has no keyframe")?;
        let target_ok = match &target {
            CaptureTarget::Window(window_id) => self.windows().iter().any(|w| w.id == *window_id),
            CaptureTarget::Monitor(key) => self.monitor_bounds(key).is_some(),
        };
        if self.lock_state() != LockState::Unlocked || !target_ok {
            return Err("fixture source unavailable".into());
        }
        let (stop, blank, key) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(self.still_after.is_none())),
        );
        let mut replay = Replay {
            worker: None,
            stop: stop.clone(),
            blank: blank.clone(),
            key: key.clone(),
        };
        let still_after = self.still_after;
        if let Some(seconds) = still_after {
            println!("{}", still_line(seconds));
        }
        let started = Instant::now();
        replay.worker = Some(std::thread::spawn(move || {
            let mut i = first;
            let mut blank_sent = false;
            while !stop.load(Ordering::SeqCst) {
                if blank.load(Ordering::SeqCst) {
                    if !blank_sent || key.swap(false, Ordering::SeqCst) {
                        sink.frame(black.clone(), true);
                        blank_sent = true;
                    }
                } else {
                    blank_sent = false;
                    let requested = key.swap(false, Ordering::SeqCst);
                    if requested {
                        i = first;
                    }
                    let still = still_after.is_some_and(|s| started.elapsed().as_secs_f64() >= s);
                    if requested || !still {
                        sink.frame(units[i].clone(), false);
                        i += 1;
                        if i >= units.len() {
                            i = first;
                        }
                    }
                }
                std::thread::park_timeout(Duration::from_millis(u64::from(1000 / fps.max(1))));
            }
        }));
        Ok(Box::new(replay))
    }
}
