use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

struct Admitted {
    native: u32,
    platform: Arc<dyn Platform>,
    live: AtomicBool,
}
pub struct OwnedCatalog {
    windows: Vec<Admitted>,
    host: String,
}
impl OwnedCatalog {
    pub fn new(windows: Vec<Arc<dyn Platform>>) -> Result<Self, String> {
        if windows.is_empty() || windows.len() > 16 {
            return Err("admit 1 to 16 owned windows".into());
        }
        let host = windows[0].host_name();
        let mut admitted: Vec<Admitted> = Vec::new();
        for window in windows {
            let native = match window.windows().as_slice() {
                [only] => only.id,
                _ => return Err("owned window unavailable".into()),
            };
            if admitted.iter().any(|w| w.native == native) {
                return Err("duplicate owned window".into());
            }
            admitted.push(Admitted {
                native,
                platform: window,
                live: AtomicBool::new(true),
            });
        }
        Ok(Self {
            windows: admitted,
            host,
        })
    }
    fn bound(&self, id: u32) -> Option<&Admitted> {
        self.windows.get(id.checked_sub(1)? as usize)
    }
}
impl Platform for OwnedCatalog {
    fn lock_workstation(&self) {
        self.windows[0].platform.lock_workstation();
    }
    fn set_privacy_darken(&self, active: bool) -> Result<(), String> {
        self.windows[0].platform.set_privacy_darken(active)
    }
    fn privacy_local_input(&self) -> bool {
        self.windows[0].platform.privacy_local_input()
    }

    fn audio_pipeline_verified(&self) -> bool {
        self.windows
            .iter()
            .all(|w| w.platform.audio_pipeline_verified())
    }
    fn prepare_audio_for(&self, id: u32) -> Result<Box<dyn audio::Backend>, audio::Error> {
        if self.lock_state() != LockState::Unlocked || self.target_for(id).is_none() {
            return Err(audio::Error::TargetLost);
        }
        let bound = self.bound(id).ok_or(audio::Error::WrongSource)?;
        bound.platform.prepare_audio_for(bound.native)
    }

    fn supports_stream_settings(&self) -> bool {
        self.windows
            .iter()
            .all(|w| w.platform.supports_stream_settings())
    }
    fn stop_capture_on_lock(&self) -> bool {
        true
    }
    fn host_name(&self) -> String {
        self.host.clone()
    }
    fn windows(&self) -> Vec<WindowEntry> {
        if self.lock_state() != LockState::Unlocked {
            return vec![];
        }
        (1..=self.windows.len() as u32)
            .filter_map(|id| self.target_for(id))
            .collect()
    }
    fn target_for(&self, id: u32) -> Option<WindowEntry> {
        let bound = self.bound(id)?;
        if !bound.live.load(Ordering::SeqCst) {
            return None;
        }
        let Some(mut entry) = bound.platform.target_for(bound.native) else {
            if !bound.platform.window_suspended(bound.native) {
                bound.live.store(false, Ordering::SeqCst);
            }
            return None;
        };
        entry.id = id;
        Some(entry)
    }
    fn window_suspended(&self, id: u32) -> bool {
        let Some(bound) = self.bound(id) else {
            return false;
        };
        bound.live.load(Ordering::SeqCst)
            && self.lock_state() == LockState::Unlocked
            && bound.platform.window_suspended(bound.native)
    }
    fn lock_state(&self) -> LockState {
        self.windows
            .iter()
            .map(|w| w.platform.lock_state())
            .find(|s| *s != LockState::Unlocked)
            .unwrap_or(LockState::Unlocked)
    }
    fn facts(&self, _: u32) -> Option<WindowFacts> {
        None
    }
    fn hit_test(&self, _: u32) -> Box<dyn HitTest + '_> {
        Box::new(super::DenyAllHitTest)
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
        let CaptureTarget::Window(id) = target else {
            return Err("explicit owned source required".into());
        };
        if self.lock_state() != LockState::Unlocked {
            return Err("locked".into());
        }
        self.target_for(id).ok_or("unowned or stale source")?;
        let bound = self.bound(id).ok_or("unowned source")?;
        bound.platform.start_video_scaled(
            CaptureTarget::Window(bound.native),
            fps,
            bitrate,
            scale,
            sink,
        )
    }
}

pub(super) fn logical_points(pixels: i32, dpi: u32) -> Option<i32> {
    if dpi == 0 || pixels <= 0 {
        return None;
    }
    let dpi = i64::from(dpi);
    i32::try_from(((i64::from(pixels) * 96 + dpi / 2) / dpi).max(1)).ok()
}

#[derive(Clone, Copy)]
pub(super) struct Binding {
    pub hwnd: usize,
    pub pid: u32,
    pub tid: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Presence {
    Shown,
    Minimized,
    Gone,
}
impl Binding {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn presence(
        &self,
        (hwnd, pid, tid): (usize, u32, u32),
        marked: bool,
        visible: bool,
        iconic: bool,
    ) -> Presence {
        if !visible || !self.matches(hwnd, pid, tid, marked) {
            Presence::Gone
        } else if iconic {
            Presence::Minimized
        } else {
            Presence::Shown
        }
    }
    pub fn matches(&self, hwnd: usize, pid: u32, tid: u32, marked: bool) -> bool {
        marked
            && self.hwnd == hwnd
            && self.pid != 0
            && self.pid == pid
            && self.tid != 0
            && self.tid == tid
    }
}
