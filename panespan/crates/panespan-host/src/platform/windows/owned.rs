use super::*;
use crate::platform::owned_catalog::{Binding, Presence};
use crate::platform::CaptureTarget;
use std::sync::atomic::{AtomicBool, Ordering};

struct Lifetime {
    binding: Binding,
    key: Vec<u16>,
    live: AtomicBool,
}
impl Lifetime {
    fn handle(&self) -> HWND {
        HWND(self.binding.hwnd as *mut _)
    }
    fn marked(&self) -> bool {
        unsafe { GetPropW(self.handle(), PCWSTR(self.key.as_ptr())).0 as usize == 1 }
    }
    fn presence(&self) -> Presence {
        if !self.live.load(Ordering::SeqCst) {
            return Presence::Gone;
        }
        let mut pid = 0;
        let tid = unsafe { GetWindowThreadProcessId(self.handle(), Some(&mut pid)) };

        let locked = console_state() != LockState::Unlocked;
        let (visible, iconic) = unsafe {
            (
                IsWindowVisible(self.handle()).as_bool(),
                IsIconic(self.handle()).as_bool(),
            )
        };
        let presence = self.binding.presence(
            (self.handle().0 as usize, pid, tid),
            self.marked(),
            visible || locked,
            iconic && !locked,
        );

        if presence == Presence::Gone {
            self.live.store(false, Ordering::SeqCst);
        }
        presence
    }
    fn valid(&self) -> bool {
        self.presence() == Presence::Shown
    }
    fn suspended(&self) -> bool {
        self.presence() == Presence::Minimized
    }
}
impl Drop for Lifetime {
    fn drop(&mut self) {
        if self.marked() {
            unsafe {
                let _ = RemovePropW(self.handle(), PCWSTR(self.key.as_ptr()));
            }
        }
    }
}
struct Owned {
    base: WindowsPlatform,
    lifetime: Arc<Lifetime>,
}
struct BoundSink {
    lifetime: Arc<Lifetime>,
    sink: Arc<dyn VideoSink>,
}
impl VideoSink for BoundSink {
    fn allowed(&self) -> bool {
        self.lifetime.presence() != Presence::Gone && self.sink.allowed()
    }
    fn frame(&self, frame: panespan_core::hevc::AccessUnit, blank: bool) {
        if self.allowed() {
            self.sink.frame(frame, blank);
        }
    }
    fn is_finished(&self) -> bool {
        self.lifetime.presence() == Presence::Gone || self.sink.is_finished()
    }
    fn stop_reason(&self) -> Option<crate::platform::capture_diag::SinkStopReason> {
        self.sink.stop_reason()
    }
    fn finished(&self) {
        self.sink.finished();
    }
}

const BASE_ID: u32 = 1;
pub fn admit(hwnd: usize) -> Result<Arc<dyn Platform>, String> {
    let h = HWND(hwnd as *mut _);
    let mut pid = 0;
    let tid = unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if pid == 0 || tid == 0 {
        return Err("owned window unavailable".into());
    }
    let guid = unsafe { windows::Win32::System::Com::CoCreateGuid() }
        .map_err(|_| "cannot create window lifetime marker")?;
    let key = wide(&format!("Sill-owned-{guid:?}"));
    unsafe { SetPropW(h, PCWSTR(key.as_ptr()), Some(HANDLE(1usize as *mut _))) }
        .map_err(|_| "cannot mark owned window lifetime")?;
    let lifetime = Arc::new(Lifetime {
        binding: Binding { hwnd, pid, tid },
        key,
        live: AtomicBool::new(true),
    });
    if !lifetime.valid() {
        return Err("owned window changed during admission".into());
    }
    let base = WindowsPlatform::new(&[hwnd as isize], None)?;
    if !lifetime.valid() {
        return Err("owned window changed during admission".into());
    }
    Ok(Arc::new(Owned { base, lifetime }))
}
impl Platform for Owned {
    fn lock_workstation(&self) {
        self.base.lock_workstation();
    }
    fn set_privacy_darken(&self, active: bool) -> Result<(), String> {
        self.base.set_privacy_darken(active)
    }
    fn privacy_local_input(&self) -> bool {
        self.base.privacy_local_input()
    }

    fn prepare_audio_for(
        &self,
        id: u32,
    ) -> Result<Box<dyn crate::platform::audio::Backend>, crate::platform::audio::Error> {
        use crate::platform::audio::Error;
        if self.lock_state() != LockState::Unlocked || self.target_for(id).is_none() {
            return Err(Error::TargetLost);
        }
        let life = self.lifetime.clone();
        super::audio::prepare(
            life.binding.pid,
            Box::new(move || life.valid() && console_state() == LockState::Unlocked),
        )
    }

    fn supports_stream_settings(&self) -> bool {
        self.base.supports_stream_settings()
    }
    fn stop_capture_on_lock(&self) -> bool {
        true
    }
    fn host_name(&self) -> String {
        self.base.host_name()
    }
    fn windows(&self) -> Vec<WindowEntry> {
        if !self.lifetime.valid() {
            return Vec::new();
        }

        let Some(entry) = self.base.target_for(BASE_ID) else {
            return Vec::new();
        };
        if self.lifetime.valid() {
            vec![entry]
        } else {
            Vec::new()
        }
    }
    fn window_suspended(&self, id: u32) -> bool {
        id == BASE_ID && console_state() == LockState::Unlocked && self.lifetime.suspended()
    }
    fn lock_state(&self) -> LockState {
        self.base.lock_state()
    }
    fn facts(&self, _: u32) -> Option<WindowFacts> {
        None
    }
    fn hit_test(&self, _: u32) -> Box<dyn HitTest + '_> {
        Box::new(crate::platform::DenyAllHitTest)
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
        if target != CaptureTarget::Window(BASE_ID)
            || self.lock_state() != LockState::Unlocked
            || self.target_for(BASE_ID).is_none()
        {
            return Err("owned window unavailable".into());
        }
        let sink = Arc::new(BoundSink {
            lifetime: self.lifetime.clone(),
            sink,
        });
        self.base
            .start_video_scaled(CaptureTarget::Window(BASE_ID), fps, bitrate, scale, sink)
    }
}
