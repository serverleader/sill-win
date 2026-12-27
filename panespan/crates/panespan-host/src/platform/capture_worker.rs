#![allow(dead_code)]
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Condvar, Mutex,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
pub const START_TIMEOUT: &str = "Capture startup did not answer in time.";

pub const RETIRE_TIMEOUT: Duration = Duration::from_secs(5);
const RETIRE_POLL_SLICE: Duration = Duration::from_millis(25);

#[derive(Default)]
struct SlotState {
    thread: Option<JoinHandle<()>>,
    exited: bool,
}

pub struct Slot {
    state: Mutex<SlotState>,
    retired: Condvar,
    retire_timeout: Duration,
}

impl Default for Slot {
    fn default() -> Self {
        Self::with_retire_timeout(RETIRE_TIMEOUT)
    }
}

pub struct Worker {
    cancel: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
}

impl Slot {
    pub fn with_retire_timeout(retire_timeout: Duration) -> Self {
        Self {
            state: Mutex::new(SlotState::default()),
            retired: Condvar::new(),
            retire_timeout,
        }
    }

    pub fn reap(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.thread.as_ref().is_some_and(|t| t.is_finished()) {
            let _ = state.thread.take().unwrap().join();
            state.exited = false;
        }
        state.thread.is_none()
    }

    fn notify_retired(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.exited = true;
        self.retired.notify_all();
    }

    pub fn spawn(
        self: &Arc<Self>,
        run: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
    ) -> Result<Worker, String> {
        self.spawn_until(self.retire_timeout, || true, run)
    }

    pub fn spawn_until(
        self: &Arc<Self>,
        timeout: Duration,
        keep_waiting: impl Fn() -> bool,
        run: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
    ) -> Result<Worker, String> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if state.thread.as_ref().is_some_and(|t| t.is_finished()) {
                let _ = state.thread.take().unwrap().join();
                state.exited = false;
            }
            if state.thread.is_none() {
                break;
            }
            if !keep_waiting() {
                return Err(
                    "capture startup cancelled while waiting for previous capture worker to exit"
                        .into(),
                );
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(if timeout.is_zero() {
                    "previous capture worker has not exited; retry after it retires".into()
                } else {
                    format!(
                        "previous capture worker has not exited after {} ms; retry after it retires",
                        timeout.as_millis()
                    )
                });
            }
            if state.exited {
                drop(state);
                std::thread::sleep(remaining.min(Duration::from_millis(1)));
                state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            } else {
                let slice = remaining.min(RETIRE_POLL_SLICE);
                let (guard, _) = self
                    .retired
                    .wait_timeout(state, slice)
                    .unwrap_or_else(|e| e.into_inner());
                state = guard;
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let (c, f, slot_ref) = (cancel.clone(), finished.clone(), Arc::clone(self));
        let thread = std::thread::Builder::new()
            .name("owned-capture".into())
            .spawn(move || {
                struct Finished {
                    finished: Arc<AtomicBool>,
                    cancel: Arc<AtomicBool>,
                    slot: Arc<Slot>,
                }
                impl Drop for Finished {
                    fn drop(&mut self) {
                        self.cancel.store(true, Ordering::SeqCst);
                        self.finished.store(true, Ordering::SeqCst);
                        self.slot.notify_retired();
                    }
                }
                let _finished = Finished {
                    finished: f,
                    cancel: c.clone(),
                    slot: slot_ref,
                };
                run(c);
            })
            .map_err(|e| e.to_string())?;
        state.thread = Some(thread);
        state.exited = false;
        Ok(Worker { cancel, finished })
    }
}
impl Worker {
    pub fn stopped(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }
    pub fn wait_ready(
        &self,
        ready: &mpsc::Receiver<Result<(), String>>,
        timeout: Duration,
    ) -> Result<(), String> {
        let result = ready
            .recv_timeout(timeout)
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => START_TIMEOUT.to_string(),
                mpsc::RecvTimeoutError::Disconnected => {
                    "capture worker exited during startup".to_string()
                }
            })
            .and_then(|r| r);
        if result.is_err() {
            self.cancel.store(true, Ordering::SeqCst)
        }
        result
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst)
    }
}

pub struct RevocableSink {
    pub cancel: Arc<AtomicBool>,
    pub sink: Arc<dyn super::VideoSink>,
}
impl super::VideoSink for RevocableSink {
    fn allowed(&self) -> bool {
        !self.cancel.load(Ordering::SeqCst) && self.sink.allowed()
    }
    fn frame(&self, frame: panespan_core::hevc::AccessUnit, blank: bool) {
        if self.allowed() {
            self.sink.frame(frame, blank)
        }
    }
    fn is_finished(&self) -> bool {
        self.cancel.load(Ordering::SeqCst) || self.sink.is_finished()
    }
    fn finished(&self) {
        self.sink.finished()
    }
}
