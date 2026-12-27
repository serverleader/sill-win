#![cfg_attr(not(windows), allow(dead_code))]

pub mod qr;
pub mod scene;
pub mod settings;
pub mod state;

use panespan_core::trust::Store;
use settings::Settings;
use state::Device;
use std::path::Path;
use std::time::{Duration, Instant};

pub const SETTINGS_FILE: &str = "app-settings.txt";

pub const HOST_LOG_FILE: &str = "host.log";
const MAX_LOG_BYTES: u64 = 256 * 1024;

pub fn sanitize_log_line(line: &str) -> Option<String> {
    let trimmed = line.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("Pairing link:") || trimmed.to_ascii_lowercase().contains("sill://") {
        return None;
    }
    let clean = if let Some((before, _)) = trimmed.split_once("Enter this code in Sill:") {
        format!(
            "{}Pairing code shown (redacted).",
            before.trim_end_matches(|c: char| c.is_whitespace())
        )
    } else {
        trimmed.to_string()
    };
    let safe: String = clean
        .chars()
        .filter(|&c| c == '\t' || (!c.is_control() && c != '\u{7F}'))
        .collect();
    if safe.is_empty() {
        None
    } else {
        Some(safe)
    }
}

pub fn append_host_log(dir: &Path, line: &str) -> std::io::Result<()> {
    let Some(safe) = sanitize_log_line(line) else {
        return Ok(());
    };
    use std::io::Write;
    let path = dir.join(HOST_LOG_FILE);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_LOG_BYTES) {
        let old = dir.join(format!("{HOST_LOG_FILE}.old"));
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(&path, &old);
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    writeln!(file, "{safe}")
}

pub fn load_settings(dir: &Path) -> Settings {
    match std::fs::read_to_string(dir.join(SETTINGS_FILE)) {
        Ok(text) => Settings::from_text(&text),
        Err(_) => Settings::default(),
    }
}

pub fn save_settings(dir: &Path, settings: &Settings) -> std::io::Result<()> {
    let part = dir.join(format!("{SETTINGS_FILE}.part"));
    std::fs::write(&part, settings.to_text())?;
    std::fs::rename(&part, dir.join(SETTINGS_FILE))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveKind {
    Normal,
    Rdp(bool),

    RdpReconcile,
}

pub struct SaveOutcome {
    pub seq: u64,
    pub kind: SaveKind,
    pub saved_allow_rdp: bool,
    pub result: std::io::Result<()>,
}

struct SaveJob {
    seq: u64,
    settings: Settings,
    kind: SaveKind,
}

struct WriterQueue {
    jobs: std::collections::VecDeque<SaveJob>,
    in_flight: bool,
    closed: bool,

    scrub_normal_from_seq: Option<u64>,
}

pub struct SettingsWriter {
    queue: Option<std::sync::Arc<(std::sync::Mutex<WriterQueue>, std::sync::Condvar)>>,
    rx: std::sync::mpsc::Receiver<SaveOutcome>,
    next_seq: u64,
    rdp_seq: u64,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl SettingsWriter {
    pub fn new(dir: std::path::PathBuf) -> Self {
        Self::with_saver(move |settings| save_settings(&dir, settings))
    }

    fn with_saver(mut save: impl FnMut(&Settings) -> std::io::Result<()> + Send + 'static) -> Self {
        let queue = std::sync::Arc::new((
            std::sync::Mutex::new(WriterQueue {
                jobs: std::collections::VecDeque::new(),
                in_flight: false,
                closed: false,
                scrub_normal_from_seq: None,
            }),
            std::sync::Condvar::new(),
        ));
        let worker_queue = std::sync::Arc::clone(&queue);
        let (out_tx, rx) = std::sync::mpsc::channel::<SaveOutcome>();
        let spawned = std::thread::Builder::new()
            .name("panespan-settings-writer".into())
            .spawn(move || loop {
                let job = {
                    let (lock, ready) = &*worker_queue;
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while guard.jobs.is_empty() && !guard.closed {
                        guard = ready.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                    match guard.jobs.pop_front() {
                        Some(job) => {
                            guard.in_flight = true;
                            job
                        }
                        None => break,
                    }
                };
                let saved_allow_rdp = job.settings.get(settings::Key::AllowRdp);
                let result = save(&job.settings);
                let failed = result.is_err();
                let (lock, ready) = &*worker_queue;
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                if failed {
                    match job.kind {
                        SaveKind::Rdp(true) => {
                            let mut saw_newer_rdp = false;
                            for pending in &mut guard.jobs {
                                if matches!(pending.kind, SaveKind::Rdp(_)) {
                                    saw_newer_rdp = true;
                                    break;
                                }
                                pending.settings.set(settings::Key::AllowRdp, false);
                            }
                            if !saw_newer_rdp {
                                guard.scrub_normal_from_seq = Some(job.seq);
                            }
                        }
                        SaveKind::Rdp(false) | SaveKind::RdpReconcile => {
                            for pending in &mut guard.jobs {
                                pending.settings.set(settings::Key::AllowRdp, false);
                            }
                        }
                        SaveKind::Normal => {}
                    }
                }
                let _ = out_tx.send(SaveOutcome {
                    seq: job.seq,
                    kind: job.kind,
                    saved_allow_rdp,
                    result,
                });
                guard.in_flight = false;
                ready.notify_all();
            });
        match spawned {
            Ok(handle) => Self {
                queue: Some(queue),
                rx,
                next_seq: 0,
                rdp_seq: 0,
                worker: Some(handle),
            },
            Err(_) => Self {
                queue: None,
                rx,
                next_seq: 0,
                rdp_seq: 0,
                worker: None,
            },
        }
    }

    pub fn enqueue(&mut self, mut settings: Settings, kind: SaveKind) -> Result<u64, String> {
        let Some(queue) = &self.queue else {
            return Err("settings writer unavailable".into());
        };
        let (lock, ready) = &**queue;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return Err("settings writer stopped".into());
        }
        self.next_seq += 1;
        let seq = self.next_seq;
        match kind {
            SaveKind::Rdp(_) => {
                self.rdp_seq = seq;
                guard.scrub_normal_from_seq = None;
            }
            SaveKind::RdpReconcile => {
                guard.scrub_normal_from_seq = None;
            }
            SaveKind::Normal => {
                if guard.scrub_normal_from_seq.is_some() {
                    settings.set(settings::Key::AllowRdp, false);
                }
            }
        }
        guard.jobs.push_back(SaveJob {
            seq,
            settings,
            kind,
        });
        ready.notify_one();
        Ok(seq)
    }

    fn clear_scrub_if(&self, seq: u64) {
        if let Some(queue) = &self.queue {
            let (lock, _) = &**queue;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if guard.scrub_normal_from_seq == Some(seq) {
                guard.scrub_normal_from_seq = None;
            }
        }
    }

    pub fn try_recv(&self) -> Option<SaveOutcome> {
        self.rx.try_recv().ok()
    }

    pub fn latest_seq(&self) -> u64 {
        self.next_seq
    }

    pub fn latest_rdp_seq(&self) -> u64 {
        self.rdp_seq
    }

    fn wait_idle(&self, deadline: Instant) -> bool {
        let Some(queue) = &self.queue else {
            return true;
        };
        let (lock, ready) = &**queue;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while (!guard.jobs.is_empty() || guard.in_flight) && Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (next, _) = ready
                .wait_timeout(guard, left)
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
        guard.jobs.is_empty() && !guard.in_flight
    }

    pub fn shutdown(&mut self, state: &mut state::State, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let mut timed_out = !self.wait_idle(deadline);
        let mut rdp_error: Option<String> = None;
        let _ = apply_save_outcomes_inner(state, self, &mut rdp_error);
        if !timed_out {
            timed_out = !self.wait_idle(deadline);
            let _ = apply_save_outcomes_inner(state, self, &mut rdp_error);
        }
        if let Some(queue) = self.queue.take() {
            let (lock, ready) = &*queue;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.closed = true;
            ready.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                timed_out = true;
            }
        }
        if timed_out {
            return Err("pending settings writes did not finish before exit".into());
        }
        if let Some(why) = rdp_error {
            return Err(why);
        }
        Ok(())
    }
}

pub fn apply_save_outcomes(
    state: &mut state::State,
    saver: &mut SettingsWriter,
) -> Vec<state::Effect> {
    let mut ignored = None;
    apply_save_outcomes_inner(state, saver, &mut ignored)
}

fn apply_save_outcomes_inner(
    state: &mut state::State,
    saver: &mut SettingsWriter,
    rdp_failure: &mut Option<String>,
) -> Vec<state::Effect> {
    let mut effects = Vec::new();
    let mut need_reconcile = false;
    while let Some(outcome) = saver.try_recv() {
        match outcome.result {
            Err(e) => {
                let why = e.to_string();
                match outcome.kind {
                    SaveKind::Rdp(on) => {
                        if on {
                            saver.clear_scrub_if(outcome.seq);
                        }
                        if !on || outcome.seq == saver.latest_rdp_seq() {
                            if !on {
                                *rdp_failure = Some(format!(
                                    "Allow over Remote Desktop opt-out could not be saved: {why}"
                                ));
                            }
                            effects.extend(state.rdp_save_failed(on, &why));
                            if !on && saver.latest_seq() > outcome.seq {
                                need_reconcile = true;
                            }
                        }
                    }
                    SaveKind::RdpReconcile => {
                        *rdp_failure = Some(format!(
                            "Allow over Remote Desktop rollback could not be saved: {why}"
                        ));
                        effects.extend(state.rdp_save_failed(false, &why));
                    }
                    SaveKind::Normal => {
                        if outcome.seq == saver.latest_seq() {
                            state.notice = Some(format!("The settings could not be saved: {why}"));
                        }
                    }
                }
            }
            Ok(()) => {
                if outcome.saved_allow_rdp
                    && !state.settings.get(settings::Key::AllowRdp)
                    && outcome.seq == saver.latest_seq()
                {
                    need_reconcile = true;
                }
            }
        }
    }
    if need_reconcile && !state.settings.get(settings::Key::AllowRdp) {
        if let Err(why) = saver.enqueue(state.settings.clone(), SaveKind::RdpReconcile) {
            *rdp_failure = Some(format!(
                "Allow over Remote Desktop rollback could not be queued: {why}"
            ));
            effects.extend(state.rdp_save_failed(false, &why));
        }
    }
    effects
}

pub fn devices(store: &Store) -> Result<(Vec<Device>, usize), String> {
    let trust = store.load_trust().map_err(|e| e.to_string())?;
    let paired = trust
        .paired
        .into_iter()
        .map(|d| Device {
            fingerprint: d.fingerprint,
            name: d.name,
            method: d.method,
        })
        .collect();
    Ok((paired, trust.revoked.len()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopOutcome {
    Exited,
    Killed,
    KillFailed,
    TimedOut,
}

trait Stoppable {
    fn exited(&mut self) -> std::io::Result<bool>;
    fn kill(&mut self) -> std::io::Result<()>;
}

impl Stoppable for std::process::Child {
    fn exited(&mut self) -> std::io::Result<bool> {
        self.try_wait().map(|status| status.is_some())
    }

    fn kill(&mut self) -> std::io::Result<()> {
        std::process::Child::kill(self)
    }
}

pub fn stop_child(child: &mut std::process::Child, grace: Duration, kill_wait: Duration) {
    stop_process(
        child,
        grace,
        kill_wait,
        Duration::from_millis(50),
        std::thread::sleep,
    );
}

fn stop_process(
    child: &mut impl Stoppable,
    grace: Duration,
    kill_wait: Duration,
    poll: Duration,
    mut sleep: impl FnMut(Duration),
) -> StopOutcome {
    let until = Instant::now() + grace;
    loop {
        match child.exited() {
            Ok(true) => return StopOutcome::Exited,
            Ok(false) => {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                sleep(poll.min(left));
            }
            Err(_) => break,
        }
    }
    if child.kill().is_err() {
        let _ = child.exited();
        return StopOutcome::KillFailed;
    }
    let until = Instant::now() + kill_wait;
    loop {
        match child.exited() {
            Ok(true) => return StopOutcome::Killed,
            Ok(false) => {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return StopOutcome::TimedOut;
                }
                sleep(poll.min(left));
            }
            Err(_) => return StopOutcome::TimedOut,
        }
    }
}
