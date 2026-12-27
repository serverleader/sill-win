use crate::platform::{audio::Capture, Platform};
use panespan_core::messages::LockState;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex, Weak,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

struct Lease {
    valid: Arc<AtomicBool>,
    claimed: AtomicBool,
}
impl Lease {
    fn cancel(&self) {
        self.valid.store(false, Ordering::SeqCst);
    }
    fn valid(&self) -> bool {
        self.valid.load(Ordering::SeqCst)
    }
}
#[derive(Default)]
struct Selection {
    generation: u64,
    owner: Weak<()>,
    window: Option<u32>,
    lease: Option<Arc<Lease>>,
}
#[derive(Default)]
pub struct HostAudio {
    selection: Mutex<Selection>,
    worker_busy: Arc<AtomicBool>,
    epochs: Arc<crate::platform::audio_time::Epochs>,
}
impl HostAudio {
    #[allow(dead_code)]
    pub fn opt_in(&self) -> bool {
        let mut s = self.selection.lock().unwrap();
        if s.owner.upgrade().is_none() || s.window.is_none() {
            return false;
        }
        if let Some(old) = s.lease.take() {
            old.cancel();
        }
        s.lease = Some(Arc::new(Lease {
            valid: Arc::new(AtomicBool::new(true)),
            claimed: AtomicBool::new(false),
        }));
        true
    }
    pub fn revoke(&self) {
        let mut s = self.selection.lock().unwrap();
        if let Some(old) = s.lease.take() {
            old.cancel();
        }
    }
    pub fn replace_session(&self, generation: u64) {
        let mut s = self.selection.lock().unwrap();
        if generation < s.generation {
            return;
        }
        if let Some(old) = s.lease.take() {
            old.cancel();
        }
        s.generation = generation;
        s.owner = Weak::new();
        s.window = None;
    }
    fn bind(&self, owner: &Arc<()>, generation: u64, window: Option<u32>) {
        let mut s = self.selection.lock().unwrap();
        if generation < s.generation {
            return;
        }
        if Weak::ptr_eq(&s.owner, &Arc::downgrade(owner)) && s.window == window {
            return;
        }
        if let Some(old) = s.lease.take() {
            old.cancel();
        }
        s.generation = generation;
        s.owner = Arc::downgrade(owner);
        s.window = window;
    }
    fn revoke_owner(&self, owner: &Arc<()>) {
        let mut s = self.selection.lock().unwrap();
        if Weak::ptr_eq(&s.owner, &Arc::downgrade(owner)) {
            if let Some(old) = s.lease.take() {
                old.cancel();
            }
            s.window = None;
        }
    }
    fn lease(&self, owner: &Arc<()>) -> Option<(u32, Arc<Lease>)> {
        let s = self.selection.lock().unwrap();
        if !Weak::ptr_eq(&s.owner, &Arc::downgrade(owner)) {
            return None;
        }
        let lease = s.lease.as_ref()?;
        (lease.valid()).then(|| (s.window.unwrap(), lease.clone()))
    }
}
struct Worker {
    lease: Arc<Lease>,
    handle: Option<JoinHandle<()>>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.lease.cancel();

        if self.handle.as_ref().is_some_and(|h| h.is_finished()) {
            let _ = self.handle.take().unwrap().join();
        }
    }
}
pub struct SessionAudio {
    generation: u64,
    owner: Arc<()>,
    worker: Option<Worker>,
}
impl Default for SessionAudio {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self::new(NEXT.fetch_add(1, Ordering::SeqCst))
    }
}
impl SessionAudio {
    pub fn new(generation: u64) -> Self {
        Self {
            generation,
            owner: Arc::new(()),
            worker: None,
        }
    }
    pub fn select(&mut self, host: &HostAudio, window: Option<u32>) {
        self.stop();
        host.bind(&self.owner, self.generation, window);
    }
    pub fn cancel(&mut self, host: &HostAudio) {
        host.revoke_owner(&self.owner);
        self.stop();
    }
    fn stop(&mut self) {
        self.worker = None;
    }
    pub fn tick(
        &mut self,
        host: &HostAudio,
        platform: Arc<dyn Platform>,
        test_lock: &crate::server::TestLock,
    ) {
        if self
            .worker
            .as_ref()
            .is_some_and(|w| !w.lease.valid() || w.handle.as_ref().is_some_and(|h| h.is_finished()))
        {
            self.stop();
        }
        if self.worker.is_some() {
            return;
        }
        let Some((window, lease)) = host.lease(&self.owner) else {
            return;
        };

        if !platform.audio_pipeline_verified() {
            lease.cancel();
            return;
        }
        if lease.claimed.swap(true, Ordering::SeqCst) {
            return;
        }
        if host
            .worker_busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            lease.cancel();
            return;
        }
        let epochs = host.epochs.clone();
        let busy = host.worker_busy.clone();
        let worker_lease = lease.clone();
        let test_lock = test_lock.clone();
        let result = std::thread::Builder::new()
            .name("selected-audio".into())
            .spawn(move || {
                struct Finish {
                    busy: Arc<AtomicBool>,
                    lease: Arc<Lease>,
                }
                impl Drop for Finish {
                    fn drop(&mut self) {
                        self.lease.cancel();
                        self.busy.store(false, Ordering::SeqCst);
                    }
                }
                let _finish = Finish {
                    busy,
                    lease: worker_lease.clone(),
                };
                let allowed = || {
                    worker_lease.valid()
                        && crate::server::lock_now(platform.as_ref(), &test_lock, "the sound")
                            == LockState::Unlocked
                        && platform.target_for(window).is_some()
                };
                if !allowed() {
                    return;
                }
                let Ok(mut backend) = platform.prepare_audio_for(window) else {
                    return;
                };
                if !allowed() {
                    backend.stop();
                    return;
                }
                let source = backend.source();
                let Ok(mut capture) = Capture::start_with_consent(
                    backend,
                    &source,
                    worker_lease.valid.clone(),
                    Instant::now(),
                ) else {
                    return;
                };
                let mut timeline = crate::platform::audio_time::Timeline::new(source, epochs);
                while allowed() {
                    match capture.poll_timed(Instant::now(), &mut timeline) {
                        Ok(block) => {
                            if !allowed() {
                                drop(block);
                                break;
                            }
                            drop(block);
                        }
                        Err(_) => break,
                    }
                    std::thread::park_timeout(Duration::from_millis(4));
                }
                capture.revoke();
            });
        match result {
            Ok(handle) => {
                self.worker = Some(Worker {
                    lease,
                    handle: Some(handle),
                })
            }
            Err(_) => {
                lease.cancel();
                host.worker_busy.store(false, Ordering::SeqCst);
            }
        }
    }
}
impl Drop for SessionAudio {
    fn drop(&mut self) {
        self.stop();
    }
}
