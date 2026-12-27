use crate::platform::capture_diag::{
    ActiveStopReason, CaptureRetirement, CaptureTargetKind, SinkStopReason,
};
use crate::platform::ClipboardPermit;
use crate::platform::{
    order_monitor_stops, selected_monitor, supported_window_command, AppPermit, CaptureTarget,
    CatalogPermit, FitOutcome, FitRecord, MonitorStop, Platform, RestoreOutcome, ThumbnailJob,
    ThumbnailSchedule, VideoSink, VideoStream, WindowCommandPermit,
};

use crate::tls::{self, TlsConfigs};
use panespan_core::clipboard_adapter::{ClipboardAdapter, Received};
use panespan_core::hevc::{encode_parameter_sets, AccessUnit};
use panespan_core::identity::{b64url, Fingerprint, Identity};
use panespan_core::input::{parse_event, InputGate};
use panespan_core::messages::*;
use panespan_core::origin::{classify, Door, Origin};
use panespan_core::pairing::{
    grouped, LinkAddress, PairLink, PairingWindow, Verdict, WINDOW_LIFETIME,
};
use panespan_core::trust::{ClipboardMode, PairedDevice, PeerStatus, Store, TrustList};
use panespan_core::wire::{self, kind, Reader};
use rustls::server::Acceptor;
use rustls::ServerConnection;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
const PAIR_REQUEST_DEADLINE: Duration = Duration::from_secs(4);
const HELLO_WAIT: Duration = Duration::from_secs(2);

const GREETING_RETRY_LIMIT: Duration = HANDSHAKE_DEADLINE;
const WRITE_TIMEOUT: Duration = Duration::from_secs(4);

const MINIMUM_DEVICE_VERSION: &str = "0";
const FIRST_MESSAGE_DEADLINE: Duration = Duration::from_secs(2);
const LOOP_REFUSALS: usize = 5;
const LOOP_WINDOW: Duration = Duration::from_secs(60);

const REFUSAL_LOG_INTERVAL: Duration = Duration::from_secs(60);
const LOOP_DELAY: Duration = Duration::from_secs(2);
const CLOSE_WAIT: Duration = Duration::from_secs(1);
const SESSION_WATCH: Duration = Duration::from_millis(100);

const BLOCKING_WAIT_KEEPALIVE: Duration = Duration::from_secs(1);
const CURSOR_WATCH: Duration = Duration::from_millis(50);
const POLL: Duration = Duration::from_millis(4);
const FPS: u32 = 60;
const BITRATE: u32 = 15_000_000;

pub(crate) const CLIPBOARD_OFF_LINE: &str = "Clipboard sharing off for this run.";

pub(crate) fn session_line(device: &Fingerprint, id: u64, event: &str) -> String {
    format!("Session: {} #{id} {event}.", &b64url(device)[..10])
}

fn valid_bitrate(rate: u64) -> bool {
    matches!(
        rate,
        4_000_000 | 8_000_000 | 15_000_000 | 25_000_000 | 40_000_000 | 80_000_000 | 150_000_000
    )
}

fn viewport_fps(payload: &[u8]) -> Option<u32> {
    Viewport::parse(payload).map(|v| v.fps.unwrap_or(60).clamp(24, 120) as u32)
}

const MAX_PENDING: usize = 8;
const MAX_PENDING_PER_IP: usize = 2;
const FAILURES_BEFORE_BACKOFF: usize = 5;
const FAILURE_SPAN: f64 = 60.0;

const BACKOFF: f64 = 300.0;

const BLACK_PARAMETER_SETS: &[u8] = &[
    0x04, 0x03, 0x00, 0x18, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00,
    0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x92, 0x80, 0x90, 0x00, 0x29, 0x42, 0x01,
    0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e,
    0xa0, 0x20, 0x81, 0x05, 0x96, 0x4a, 0x92, 0x4c, 0xaf, 0x01, 0x68, 0x08, 0x00, 0x00, 0x03, 0x00,
    0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x40, 0x00, 0x07, 0x44, 0x01, 0xc1, 0x72, 0xb4, 0x22, 0x40,
];
const BLACK_FRAME: &[u8] = &[
    0x00, 0x00, 0x00, 0x0f, 0x28, 0x01, 0xaf, 0x13, 0x80, 0xe6, 0x68, 0xe3, 0xff, 0xfd, 0x17, 0xcf,
    0xc7, 0xf6, 0xcf,
];

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

struct Admission {
    pending: HashMap<IpAddr, usize>,
    failures: HashMap<IpAddr, Vec<f64>>,
    banned: HashMap<IpAddr, f64>,

    backoff: f64,
}

impl Admission {
    fn new(backoff: f64) -> Admission {
        Admission {
            pending: HashMap::new(),
            failures: HashMap::new(),
            banned: HashMap::new(),
            backoff,
        }
    }

    fn admit(&mut self, ip: IpAddr, t: f64) -> bool {
        if self.banned.get(&ip).is_some_and(|until| t < *until) {
            return false;
        }
        self.banned.remove(&ip);
        if self.pending.values().sum::<usize>() >= MAX_PENDING
            || self.pending.get(&ip).copied().unwrap_or(0) >= MAX_PENDING_PER_IP
        {
            return false;
        }
        *self.pending.entry(ip).or_insert(0) += 1;
        true
    }

    fn admitted(&mut self, ip: IpAddr, failed: bool, t: f64) -> Option<String> {
        if let Some(n) = self.pending.get_mut(&ip) {
            *n -= 1;
            if *n == 0 {
                self.pending.remove(&ip);
            }
        }
        if !failed {
            return None;
        }
        let list = self.failures.entry(ip).or_default();
        list.retain(|f| t - f < FAILURE_SPAN);
        list.push(t);
        if list.len() < FAILURES_BEFORE_BACKOFF {
            return None;
        }
        self.failures.remove(&ip);
        self.banned.insert(ip, t + self.backoff);
        Some(format!(
            "{ip}: too many refused handshakes, refusing it for {} s",
            self.backoff
        ))
    }
}

#[derive(Default)]
struct GateRefusals(HashMap<IpAddr, Vec<Instant>>);

impl GateRefusals {
    fn refused(&mut self, source: IpAddr, now: Instant) -> bool {
        let recent = |at: &Instant| now.saturating_duration_since(*at) < LOOP_WINDOW;
        if self.0.len() > 256 {
            self.0.retain(|_, times| times.iter().any(recent));
        }
        let times = self.0.entry(source).or_default();
        times.retain(recent);
        times.push(now);
        times.len() > LOOP_REFUSALS
    }
}

struct OpenMinute {
    extra: u64,
    due: Instant,
    floor: SillVersion,
}

#[derive(Default)]
struct RefusalMinutes {
    sources: HashMap<IpAddr, OpenMinute>,

    timed: bool,
}

impl RefusalMinutes {
    fn now(&self) -> Instant {
        let now = Instant::now();

        now
    }

    fn refused(&mut self, source: IpAddr, floor: &SillVersion, now: Instant) -> bool {
        if let Some(open) = self.sources.get_mut(&source) {
            open.extra += 1;
            return false;
        }
        let open = OpenMinute {
            extra: 0,
            due: now + REFUSAL_LOG_INTERVAL,
            floor: floor.clone(),
        };
        self.sources.insert(source, open);
        true
    }

    fn ended(&mut self, now: Instant) -> Vec<String> {
        let mut lines = vec![];
        self.sources.retain(|source, open| {
            if now < open.due {
                return true;
            }
            if open.extra == 0 {
                return false;
            }
            let line = refused_count_line(open.extra, &source.to_string(), &open.floor);
            lines.push((open.due, line));
            open.extra = 0;
            open.due = now + REFUSAL_LOG_INTERVAL;
            true
        });
        lines.sort();
        lines.into_iter().map(|(_, line)| line).collect()
    }
}

#[derive(Default)]
struct RefusalLog {
    minutes: Mutex<RefusalMinutes>,
    moved: Condvar,
}

impl RefusalLog {
    fn refused(self: &Arc<Self>, line: &str, source: IpAddr, floor: &SillVersion) {
        let mut minutes = Shared::lock(&self.minutes);
        let now = minutes.now();
        if minutes.refused(source, floor, now) {
            println!("{line}");
        }
        if !minutes.timed {
            let log = Arc::clone(self);
            minutes.timed = std::thread::Builder::new()
                .name("panespan-refusal-log".into())
                .spawn(move || log.time())
                .is_ok();
        }
    }

    fn time(&self) {
        let mut minutes = Shared::lock(&self.minutes);
        loop {
            let now = minutes.now();
            for line in minutes.ended(now) {
                println!("{line}");
            }
            let Some(due) = minutes.sources.values().map(|open| open.due).min() else {
                minutes.timed = false;
                return;
            };

            minutes = self
                .moved
                .wait_timeout(minutes, due.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

const TEST_FLOOR: &str = "SILL_TEST_MIN_DEVICE_VERSION";
const TEST_GOODBYE: &str = "SILL_TEST_GOODBYE";
const TEST_LOOPBACK: &str = "SILL_TEST_LOOPBACK";
const TEST_BACKOFF: &str = "SILL_TEST_BACKOFF_SECONDS";
const TEST_PAIRING: &str = "SILL_TEST_PAIRING_TTL";
const TEST_LOCKED: &str = "SILL_TEST_LOCKED";
const TEST_LOCKED_FILE: &str = "SILL_TEST_LOCKED_FILE";
const TEST_LOCK_IGNORE: &str = "SILL_TEST_LOCK_IGNORE_MAC";
const TEST_LOCK_LOG: &str = "SILL_TEST_LOCK_LOG";
const TEST_ORIGIN: &str = "SILL_TEST_ORIGIN";
const TEST_REQUIRE_PAIRING: &str = "SILL_TEST_REQUIRE_PAIRING";
const TEST_INPUT_LOG: &str = "SILL_TEST_INPUT_LOG";
const TEST_KEYFRAME_IGNORE: &str = "SILL_TEST_KEYFRAME_IGNORE";

fn variable(name: &str) -> Option<String> {
    std::env::var_os(name).map(|raw| raw.to_string_lossy().into_owned())
}

fn only_a_test_host(name: &str) -> String {
    format!("{name} ignored: only a test host takes it (one that does not advertise and is not Sill.app itself).")
}

fn gate_floor(raw: Option<&str>, advertises: bool) -> (SillVersion, Option<String>) {
    let shipped = SillVersion::parse(MINIMUM_DEVICE_VERSION).unwrap_or_default();
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (shipped, None);
    };
    if advertises {
        return (shipped, Some(only_a_test_host(TEST_FLOOR)));
    }
    match SillVersion::parse(raw) {
        Some(floor) => (floor, None),
        None => (
            shipped,
            Some(format!("{TEST_FLOOR}={raw} ignored: not a version.")),
        ),
    }
}

fn gate_goodbye(raw: Option<&str>, advertises: bool) -> (Option<Vec<u8>>, Option<String>) {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (None, None);
    };
    if advertises {
        return (None, Some(only_a_test_host(TEST_GOODBYE)));
    }
    if decodes_as_goodbye(raw) {
        (Some(raw.as_bytes().to_vec()), None)
    } else {
        (
            None,
            Some(format!("{TEST_GOODBYE} ignored: not a Goodbye.")),
        )
    }
}

fn listen_addresses(
    raw: Option<&str>,
    advertises: bool,
    asked: &[SocketAddr],
) -> (Vec<SocketAddr>, Option<String>) {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (asked.to_vec(), None);
    };
    if advertises {
        return (asked.to_vec(), Some(only_a_test_host(TEST_LOOPBACK)));
    }
    if raw != "1" {
        let line = format!("{TEST_LOOPBACK}={raw} ignored: 1 turns it on.");
        return (asked.to_vec(), Some(line));
    }
    let loopback = |addr: &SocketAddr| SocketAddr::from(([127, 0, 0, 1], addr.port()));
    let line =
        format!("Test listener: loopback only ({TEST_LOOPBACK}); reach this host at 127.0.0.1.");
    (asked.iter().map(loopback).collect(), Some(line))
}

fn refusal_backoff(raw: Option<&str>, advertises: bool) -> (f64, Option<String>) {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (BACKOFF, None);
    };
    if advertises {
        return (BACKOFF, Some(only_a_test_host(TEST_BACKOFF)));
    }
    match raw.parse::<f64>() {
        Ok(seconds) if seconds.is_finite() && seconds > 0.0 => (seconds, None),
        _ => (BACKOFF, None),
    }
}

fn pairing_lifetime(raw: Option<&str>, advertises: bool) -> (f64, Option<String>) {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (WINDOW_LIFETIME, None);
    };
    if advertises {
        return (WINDOW_LIFETIME, Some(only_a_test_host(TEST_PAIRING)));
    }
    match raw.parse::<f64>() {
        Ok(seconds) if seconds.is_finite() && seconds > 0.0 => (seconds, None),
        _ => (WINDOW_LIFETIME, None),
    }
}

fn test_locked(raw: Option<&str>, advertises: bool) -> (bool, Option<String>) {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (false, None);
    };
    if advertises {
        return (false, Some(only_a_test_host(TEST_LOCKED)));
    }
    if raw != "1" {
        return (false, None);
    }
    let line =
        format!("Test lock: this Mac's screen counts as locked for the run ({TEST_LOCKED}).");
    (true, Some(line))
}

fn test_locked_file(raw: Option<&str>, advertises: bool) -> (Option<String>, Option<String>) {
    let Some(path) = raw.filter(|raw| !raw.is_empty()) else {
        return (None, None);
    };
    if advertises {
        return (None, Some(only_a_test_host(TEST_LOCKED_FILE)));
    }
    let line = format!("Test lock: this Mac counts as locked while {path} holds 1 and as switched to another user while it holds 2 (read at each look, once a second while a device is connected).");
    (Some(path.into()), Some(line))
}

fn test_lock_ignore(raw: Option<&str>, advertises: bool) -> (bool, Option<String>) {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (false, None);
    };
    if advertises {
        return (false, Some(only_a_test_host(TEST_LOCK_IGNORE)));
    }
    if raw != "1" {
        return (false, None);
    }
    let line = format!("Test lock: this Mac's own witnesses are ignored; the test's hooks alone decide ({TEST_LOCK_IGNORE}).");
    (true, Some(line))
}

fn test_lock_log(raw: Option<&str>, advertises: bool) -> (bool, Option<String>) {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (false, None);
    };
    if advertises {
        return (false, Some(only_a_test_host(TEST_LOCK_LOG)));
    }
    if raw != "1" {
        return (false, None);
    }
    let line = format!("Test lock: each look's witnesses are printed ({TEST_LOCK_LOG}).");
    (true, Some(line))
}

fn file_reading(path: &str) -> Option<LockState> {
    const MOST: u64 = 64;
    let file = std::fs::File::open(path).ok()?;
    let mut held = Vec::new();
    (&file).take(MOST).read_to_end(&mut held).ok()?;
    if file.metadata().ok()?.len() > MOST {
        return None;
    }
    match std::str::from_utf8(&held).ok()?.trim() {
        "1" => Some(LockState::Locked),
        "2" => Some(LockState::OffConsole),
        _ => None,
    }
}

#[derive(Clone, Default)]
pub(crate) struct TestLock {
    locked: bool,
    file: Option<String>,
    ignores_platform: bool,
    log: bool,
}

impl TestLock {
    fn over(&self, platform: LockState, cause: &str) -> LockState {
        let reading = lock_reading(platform, self.locked);
        let file = self.file.as_deref().filter(|_| !self.locked);
        let said = file.and_then(file_reading);
        let reading = match (reading, said) {
            (LockState::Unlocked, Some(said)) => said,
            (LockState::Locked, Some(LockState::OffConsole)) => LockState::OffConsole,
            (reading, _) => reading,
        };
        if self.log {
            let line = self.look_line(cause, reading, platform, said);
            let _ = writeln!(io::stdout(), "{line}");
        }
        reading
    }

    fn look_line(
        &self,
        cause: &str,
        reading: LockState,
        platform: LockState,
        said: Option<LockState>,
    ) -> String {
        let name = |reading| match reading {
            LockState::Unlocked => "unlocked",
            LockState::Locked => "screen locked",
            LockState::OffConsole => "off console",
        };
        let platform = if self.ignores_platform {
            "ignored"
        } else {
            name(platform)
        };
        let locked = if self.locked { "yes" } else { "no" };
        let file = match said {
            Some(said) => name(said),
            None if self.locked && self.file.is_some() => "unread",
            None => "none",
        };
        let reading = name(reading);
        format!("Test lock: {cause}: reads {reading}, gate {reading} (platform {platform}, test locked {locked}, file {file})")
    }
}

fn lock_reading(platform: LockState, test_locked: bool) -> LockState {
    match platform {
        LockState::Unlocked if test_locked => LockState::Locked,
        reading => reading,
    }
}

pub(crate) fn lock_now(platform: &dyn Platform, test_lock: &TestLock, cause: &str) -> LockState {
    if test_lock.ignores_platform {
        return test_lock.over(LockState::Unlocked, cause);
    }
    test_lock.over(platform.lock_state(), cause)
}

fn test_origin(raw: Option<&str>, advertises: bool) -> (TestOrigin, Option<String>) {
    let unchanged = TestOrigin::default();
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (unchanged, None);
    };
    if advertises {
        return (unchanged, Some(only_a_test_host(TEST_ORIGIN)));
    }
    if !matches!(raw, "vpn" | "internet") {
        let line = format!("{TEST_ORIGIN}={raw} ignored: vpn or internet.");
        return (unchanged, Some(line));
    }
    let elsewhere = TestOrigin {
        refuses_loopback: true,
    };
    (elsewhere, None)
}

#[derive(Clone, Copy, Default)]
pub struct TestOrigin {
    refuses_loopback: bool,
}

impl TestOrigin {
    pub fn at_start(advertises: bool) -> TestOrigin {
        let (origin, line) = test_origin(variable(TEST_ORIGIN).as_deref(), advertises);
        if let Some(line) = line {
            println!("{line}");
        }
        origin
    }

    fn admits(self, door: Door, peer: IpAddr) -> bool {
        door.admits(peer) && !(self.refuses_loopback && classify(peer) == Origin::Loopback)
    }
}

fn require_pairing(raw: Option<&str>, advertises: bool) -> (RequirePairing, Option<String>) {
    let required = RequirePairing::default();
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (required, None);
    };
    if advertises {
        return (required, Some(only_a_test_host(TEST_REQUIRE_PAIRING)));
    }
    if raw != "0" {
        return (required, None);
    }
    let line = format!(
        "Pairing not required for this run (TLS on the home door; {TEST_REQUIRE_PAIRING}=0)."
    );
    (RequirePairing { off: true }, Some(line))
}

#[derive(Clone, Copy, Default)]
pub struct RequirePairing {
    off: bool,
}

impl RequirePairing {
    pub fn at_start(advertises: bool) -> RequirePairing {
        let raw = variable(TEST_REQUIRE_PAIRING);
        let (pairing, line) = require_pairing(raw.as_deref(), advertises);
        if let Some(line) = line {
            println!("{line}");
        }
        pairing
    }

    pub fn takes(self, status: Option<PeerStatus>) -> bool {
        match status {
            Some(PeerStatus::Paired) => true,
            Some(PeerStatus::Unknown) => self.off,
            Some(PeerStatus::Revoked) | None => false,
        }
    }
}

fn input_log(raw: Option<&str>, synthetic: bool) -> (bool, Option<String>) {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (false, None);
    };
    if !synthetic {
        let line = format!("{TEST_INPUT_LOG} ignored: only a --synthetic host takes it.");
        return (false, Some(line));
    }
    if raw != "1" {
        let shown = safe_label(raw, 32);
        let line = format!("{TEST_INPUT_LOG}={shown} ignored: 1 turns it on.");
        return (false, Some(line));
    }
    let line = "Test input log: each event this host would post is printed; a --synthetic host posts none.";
    (true, Some(line.into()))
}

pub fn input_log_at_start(synthetic: bool) -> bool {
    let raw = variable(TEST_INPUT_LOG);
    let (on, line) = input_log(raw.as_deref(), synthetic);
    if let Some(line) = line {
        println!("{line}");
    }
    on
}

fn keyframe_ignore(raw: Option<&str>, synthetic: bool) -> (u64, Option<String>) {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return (0, None);
    };
    let shown = safe_label(raw, 32);
    if !synthetic {
        let line =
            format!("{TEST_KEYFRAME_IGNORE}={shown} ignored: only a --synthetic host takes it.");
        return (0, Some(line));
    }
    let count = match raw.parse::<i64>() {
        Ok(n) if n > 0 => n.unsigned_abs(),
        _ => {
            let line =
                format!("{TEST_KEYFRAME_IGNORE}={shown} ignored: a number of requests, 1 or more.");
            return (0, Some(line));
        }
    };
    let which = match count {
        1 => "the first keyframe request (kind 44)".to_string(),
        n => format!("the first {n} keyframe requests (kind 44)"),
    };
    let line = format!("Test keyframes: {which} ignored, as a Mac from before kind 44 skips every one ({TEST_KEYFRAME_IGNORE}).");
    (count, Some(line))
}

#[derive(Default)]
pub struct KeyframeIgnore {
    left: AtomicU64,
}

impl KeyframeIgnore {
    pub fn at_start(synthetic: bool) -> KeyframeIgnore {
        let raw = variable(TEST_KEYFRAME_IGNORE);
        let (count, line) = keyframe_ignore(raw.as_deref(), synthetic);
        if let Some(line) = line {
            println!("{line}");
        }
        KeyframeIgnore {
            left: AtomicU64::new(count),
        }
    }

    fn ignores(&self) -> Option<u64> {
        let before = self
            .left
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        before.ok().map(|n| n - 1)
    }
}

fn pairing_sentence(lifetime: f64, code: &str) -> String {
    let span = if lifetime == WINDOW_LIFETIME {
        "5 minutes".into()
    } else {
        format!("{lifetime} s")
    };
    format!(
        "Pairing open for {span}. Enter this code in Sill: {}",
        grouped(code)
    )
}

fn floor_at(_local: Option<IpAddr>, floor: &SillVersion) -> SillVersion {
    floor.clone()
}

struct ActiveSession {
    fingerprint: Fingerprint,
    stop: Arc<AtomicBool>,
    clipboard_effects: Arc<AtomicBool>,
    apps_effects: Arc<AtomicU64>,
    session_live: Arc<AtomicBool>,
    window_command_effects: Arc<AtomicU64>,
    catalog_effects: Arc<AtomicU64>,
    id: u64,
}

fn pen_on_target(
    pen: &panespan_core::pen::PenInput,
    facts: &panespan_core::input::WindowFacts,
    hit: &dyn panespan_core::input::HitTest,
) -> bool {
    use panespan_core::input::InputGate;
    if !facts.foreground || InputGate::check(facts).is_err() {
        return false;
    }

    pen.samples.iter().flatten().all(|sample| {
        if !(0.0..=1.0).contains(&sample.x) || !(0.0..=1.0).contains(&sample.y) {
            return false;
        }
        let (x, y) = InputGate::point(facts.rect, sample.x, sample.y);
        hit.target_at(x, y)
    })
}

fn write_cursor(
    shape: &CursorShape,
    mut write: impl FnMut(u8, &[u8]) -> io::Result<bool>,
) -> io::Result<bool> {
    let class = panespan_core::messages::CursorKind {
        standard: Some(shape.standard),
    };
    if !write(kind::CURSOR_KIND, &serde_json::to_vec(&class)?)? {
        return Ok(false);
    }
    write(kind::CURSOR_SHAPE, &shape.encode())
}

struct ImageSubscriber {
    cap: usize,
    pending: Mutex<Option<Arc<[u8]>>>,
}
#[derive(Default)]
struct ImageRelay(Mutex<Vec<std::sync::Weak<ImageSubscriber>>>);
impl ImageRelay {
    fn subscribe(&self, cap: usize) -> Arc<ImageSubscriber> {
        let inbox = Arc::new(ImageSubscriber {
            cap,
            pending: Mutex::default(),
        });
        let mut peers = Shared::lock(&self.0);
        peers.retain(|peer| peer.strong_count() > 0);
        peers.push(Arc::downgrade(&inbox));
        inbox
    }
    fn forward(&self, image: Vec<u8>, sender: Option<&Arc<ImageSubscriber>>) {
        let bytes: Arc<[u8]> = image.into();
        Shared::lock(&self.0).retain(|peer| {
            let Some(peer) = peer.upgrade() else {
                return false;
            };
            if bytes.len() <= peer.cap && !sender.is_some_and(|s| Arc::ptr_eq(s, &peer)) {
                *Shared::lock(&peer.pending) = Some(bytes.clone());
            }
            true
        });
    }
}
pub struct Shared {
    pub share_files: bool,
    pub files_dir: Option<std::path::PathBuf>,
    file_count: Arc<AtomicUsize>,
    image_relay: ImageRelay,
    pub identity: Identity,
    pub store: Store,
    pub platform: Arc<dyn Platform>,
    pub host_name: String,
    pub launch_id: String,
    pub addresses: Vec<Address>,
    pub remote_port: u16,
    pub window: Mutex<PairingWindow>,

    pairing_lifetime: f64,

    test_lock: TestLock,

    test_origin: TestOrigin,

    pub require_pairing: RequirePairing,

    keyframe_ignore: KeyframeIgnore,
    admission: Mutex<Admission>,
    floor: SillVersion,
    test_goodbye: Option<Vec<u8>>,
    gate_refusals: Mutex<GateRefusals>,
    refusal_log: Arc<RefusalLog>,
    pub privacy: Mutex<panespan_core::privacy::Privacy>,
    active: Mutex<Option<ActiveSession>>,
    next_session: AtomicU64,
    capture_owner: Mutex<()>,
    pub audio: crate::server_audio::HostAudio,
    quality: Mutex<panespan_core::quality_policy::Settings>,
    desktop_enabled: bool,

    clipboard_mode: ClipboardMode,
    clipboard_enabled: Arc<AtomicBool>,
    remote_control_enabled: Arc<AtomicBool>,

    remote_ledger: Mutex<crate::platform::remote_input::RemoteLedger>,
    apps_enabled: Arc<AtomicBool>,
    app_use: Mutex<panespan_core::messages::AppUseRecord>,

    leaving: Arc<AtomicBool>,

    ledgers: Arc<AtomicUsize>,
}

fn file_capability(lock: LockState, paired: bool, share: bool) -> Option<u32> {
    (paired && lock == LockState::Unlocked).then_some(if share {
        panespan_core::files::FilePolicy::TAKES
    } else {
        0
    })
}

fn clipboard_ready(platform: &dyn Platform, mode: ClipboardMode) -> bool {
    match mode {
        ClipboardMode::Off => false,
        ClipboardMode::Window => platform.window_clipboard_available(),
        ClipboardMode::Session => platform.clipboard_available(),
    }
}

impl Shared {
    pub fn new(
        identity: Identity,
        store: Store,
        platform: Arc<dyn Platform>,
        addresses: Vec<Address>,
        remote_port: u16,
        display_name: Option<String>,
        clipboard: ClipboardMode,
    ) -> Result<Shared, String> {
        Self::new_with_apps(
            identity,
            store,
            platform,
            addresses,
            remote_port,
            display_name,
            clipboard,
            false,
            false,
            TestOrigin::default(),
            RequirePairing::default(),
        )
    }

    pub fn new_with_apps(
        identity: Identity,
        store: Store,
        platform: Arc<dyn Platform>,
        addresses: Vec<Address>,
        remote_port: u16,
        display_name: Option<String>,
        clipboard: ClipboardMode,
        apps_enabled: bool,
        advertises: bool,
        test_origin: TestOrigin,
        require_pairing: RequirePairing,
    ) -> Result<Shared, String> {
        use ring::rand::SecureRandom;
        let mut launch = [0u8; 12];
        ring::rand::SystemRandom::new()
            .fill(&mut launch)
            .map_err(|_| "the random source failed")?;
        let host_name = display_name.unwrap_or_else(|| safe_label(&platform.host_name(), 64));
        let quality = store.load_quality().map_err(|e| e.to_string())?;
        let clipboard_enabled = Arc::new(AtomicBool::new(
            clipboard_ready(platform.as_ref(), clipboard)
                && store.load_clipboard().is_ok_and(|saved| saved == clipboard),
        ));
        let apps_enabled = Arc::new(AtomicBool::new(apps_enabled && platform.apps_available()));

        let (test_locked, lock_line) = test_locked(variable(TEST_LOCKED).as_deref(), advertises);
        let (file, file_line) = test_locked_file(variable(TEST_LOCKED_FILE).as_deref(), advertises);
        let (ignores_platform, ignore_line) =
            test_lock_ignore(variable(TEST_LOCK_IGNORE).as_deref(), advertises);
        let (log, log_line) = test_lock_log(variable(TEST_LOCK_LOG).as_deref(), advertises);
        let test_lock = TestLock {
            locked: test_locked,
            file,
            ignores_platform,
            log,
        };
        let leaving = Arc::new(AtomicBool::new(false));
        if clipboard_enabled.load(Ordering::SeqCst) {
            let test_lock = test_lock.clone();
            let gate = Arc::clone(&clipboard_enabled);
            let leaving_flag = Arc::clone(&leaving);
            let platform = Arc::downgrade(&platform);
            std::thread::Builder::new()
                .name("panespan-clipboard-lock".into())
                .spawn(move || {
                    while gate.load(Ordering::SeqCst) {
                        let Some(platform) = platform.upgrade() else {
                            break;
                        };
                        if lock_now(platform.as_ref(), &test_lock, "the clipboard's watch")
                            != LockState::Unlocked
                        {
                            if gate.swap(false, Ordering::SeqCst)
                                && !leaving_flag.load(Ordering::SeqCst)
                            {
                                println!("{CLIPBOARD_OFF_LINE}");
                            }
                            break;
                        }
                        drop(platform);
                        std::thread::sleep(Duration::from_millis(25));
                    }
                })
                .map_err(|e| format!("start clipboard lock monitor: {e}"))?;
        } else if clipboard != ClipboardMode::Off {
            println!("{CLIPBOARD_OFF_LINE}");
        }
        let desktop_enabled = platform.desktop_available();
        let (backoff, ignored) = refusal_backoff(variable(TEST_BACKOFF).as_deref(), advertises);
        if let Some(line) = ignored {
            println!("{line}");
        }
        let (lifetime, ignored) = pairing_lifetime(variable(TEST_PAIRING).as_deref(), advertises);
        if let Some(line) = ignored {
            println!("{line}");
        }
        if let Some(line) = lock_line {
            println!("{line}");
        }
        if let Some(line) = file_line {
            println!("{line}");
        }
        if let Some(line) = ignore_line {
            println!("{line}");
        }
        if let Some(line) = log_line {
            println!("{line}");
        }
        let (floor, ignored) = gate_floor(variable(TEST_FLOOR).as_deref(), advertises);
        if let Some(line) = ignored {
            println!("{line}");
        }
        let (test_goodbye, ignored) = gate_goodbye(variable(TEST_GOODBYE).as_deref(), advertises);
        if let Some(line) = ignored {
            println!("{line}");
        }
        Ok(Shared {
            share_files: true,
            files_dir: crate::files_store::default_dir(),
            file_count: Arc::default(),
            quality: Mutex::new(quality),
            audio: crate::server_audio::HostAudio::default(),
            app_use: Mutex::default(),
            identity,
            store,
            platform,
            host_name: if host_name.is_empty() {
                "PC".into()
            } else {
                host_name
            },
            launch_id: b64url(&launch),
            addresses,
            remote_port,
            window: Mutex::new(PairingWindow::default()),
            pairing_lifetime: lifetime,
            require_pairing,
            test_origin,
            test_lock,
            admission: Mutex::new(Admission::new(backoff)),
            floor,
            test_goodbye,
            gate_refusals: Mutex::new(GateRefusals::default()),
            refusal_log: Arc::default(),
            image_relay: Default::default(),
            privacy: Mutex::default(),
            active: Mutex::new(None),
            next_session: AtomicU64::new(1),
            capture_owner: Mutex::new(()),
            clipboard_mode: clipboard,
            clipboard_enabled,
            remote_control_enabled: Arc::new(AtomicBool::new(false)),
            remote_ledger: Mutex::default(),
            apps_enabled,
            desktop_enabled,
            keyframe_ignore: KeyframeIgnore::default(),
            leaving,
            ledgers: Arc::default(),
        })
    }

    pub fn ignoring(self, keyframe_ignore: KeyframeIgnore) -> Shared {
        Shared {
            keyframe_ignore,
            ..self
        }
    }

    pub fn with_remote_control(self, requested: bool) -> Self {
        if requested
            && self.platform.supports_remote_control()
            && self.store.load_remote_control().is_ok_and(|saved| saved)
        {
            self.remote_control_enabled.store(true, Ordering::SeqCst);
        }
        self
    }

    pub(crate) fn remote_control_open(&self) -> bool {
        self.remote_control_enabled.load(Ordering::SeqCst)
            && self.platform.supports_remote_control()
            && self.store.load_remote_control().is_ok_and(|saved| saved)
    }

    fn leaving(&self) -> bool {
        self.leaving.load(Ordering::SeqCst)
    }

    pub(crate) fn has_remote_held(&self) -> bool {
        !Self::lock(&self.remote_ledger).is_empty()
    }

    pub(crate) fn has_pending_remote_releases(&self) -> bool {
        Self::lock(&self.remote_ledger).has_pending()
    }

    pub(crate) fn flush_pending_remote_releases(&self) -> bool {
        let mut ledger = Self::lock(&self.remote_ledger);
        flush_pending_remote_on_unlocked(self, &mut ledger.pending)
    }

    fn try_lock_remote_ledger(
        &self,
    ) -> Option<std::sync::MutexGuard<'_, crate::platform::remote_input::RemoteLedger>> {
        match self.remote_ledger.try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    pub(crate) fn tick_pending_remote_releases(&self) -> bool {
        let Some(mut ledger) = self.try_lock_remote_ledger() else {
            return false;
        };
        flush_pending_remote_on_unlocked(self, &mut ledger.pending)
    }

    pub(crate) fn retire_session_remote_held(&self, owner: usize) -> bool {
        let mut ledger = Self::lock(&self.remote_ledger);
        ledger.retire_owner(owner);
        flush_pending_remote_on_unlocked(self, &mut ledger.pending)
    }

    fn try_retire_all_remote_held(&self) -> Option<bool> {
        let mut ledger = self.try_lock_remote_ledger()?;
        ledger.retire_active();
        Some(flush_pending_remote_on_unlocked(self, &mut ledger.pending))
    }

    fn inject_remote_tracked(
        &self,
        owner: usize,
        target: &CaptureTarget,
        actions: &[panespan_core::input::Action],
        auth: &dyn Fn(bool) -> bool,
    ) -> bool {
        let mut ledger = Self::lock(&self.remote_ledger);
        if ledger.active_owner.is_some_and(|prev| prev != owner) {
            ledger.retire_active();
        }
        if !ledger.pending.is_empty()
            && !flush_pending_remote_on_unlocked(self, &mut ledger.pending)
        {
            return false;
        }
        let ok = self
            .platform
            .inject_remote(Some(target), actions, &mut ledger.active, auth);
        ledger.active_owner = (!ledger.active.is_empty()).then_some(owner);
        ok
    }

    pub(crate) fn finish_leave(&self, patience: Duration) -> Option<String> {
        self.leaving.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + patience;
        loop {
            let released = self.try_retire_all_remote_held() == Some(true);
            if self.ledgers.load(Ordering::SeqCst) == 0 && released {
                return None;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(POLL));
        }
        let msg = match self.try_lock_remote_ledger() {
            Some(mut ledger) => {
                ledger.retire_active();
                if flush_pending_remote_on_unlocked(self, &mut ledger.pending) {
                    return None;
                }
                format!(
                    "Sill-win: host stopping while locked; could not release held remote input without touching the secure desktop: {}",
                    ledger.pending.describe()
                )
            }
            None => "Sill-win: host stopping after deadline; remote input ledger was busy with an in-flight delivery and could not be flushed".into(),
        };
        eprintln!("{msg}");
        Some(msg)
    }

    fn leave(&self) {
        let _ = self.finish_leave(SIGNAL_PATIENCE);
    }

    fn clipboard_setting_holds(&self) -> bool {
        self.store
            .load_clipboard()
            .is_ok_and(|saved| saved != ClipboardMode::Off && saved == self.clipboard_mode)
    }

    fn latch_clipboard_off(&self) {
        if self.clipboard_enabled.swap(false, Ordering::SeqCst) && !self.leaving() {
            println!("{CLIPBOARD_OFF_LINE}");
        }
    }

    fn clipboard_open(&self) -> bool {
        self.clipboard_enabled.load(Ordering::SeqCst)
            && clipboard_ready(self.platform.as_ref(), self.clipboard_mode)
            && self.clipboard_setting_holds()
    }

    fn lock_state(&self, cause: &str) -> LockState {
        lock_now(self.platform.as_ref(), &self.test_lock, cause)
    }

    fn image_clipboard_enabled(&self) -> bool {
        self.clipboard_mode == ClipboardMode::Session && self.platform.clipboard_images_enabled()
    }

    fn facts(&self, id: u32) -> Option<panespan_core::input::WindowFacts> {
        let mut facts = self.platform.facts(id)?;
        facts.session_active |= self.test_lock.ignores_platform;
        facts.session_active &= self.lock_state("a window's facts") == LockState::Unlocked;
        Some(facts)
    }

    pub fn peer_status(&self, fp: &Fingerprint) -> Option<PeerStatus> {
        self.store.load_trust().ok().map(|t| t.status(fp))
    }

    pub fn takes_session(&self, fp: &Fingerprint) -> bool {
        self.require_pairing.takes(self.peer_status(fp))
    }

    fn unpaired(&self, fp: &Fingerprint) -> bool {
        self.require_pairing.off && self.peer_status(fp) != Some(PeerStatus::Paired)
    }

    fn lock<'a, T>(m: &'a Mutex<T>) -> std::sync::MutexGuard<'a, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn open_pairing_offer(
        &self,
        now: f64,
        pairing_addrs: &[SocketAddr],
    ) -> Option<(String, PairLink)> {
        let (code, secret) = Self::lock(&self.window).open_for(
            &self.identity.fingerprint,
            now,
            self.pairing_lifetime,
        )?;
        let port = pairing_addrs
            .first()
            .map(|a| a.port())
            .unwrap_or(self.remote_port);
        let addrs: Vec<LinkAddress> = pairing_addrs
            .iter()
            .copied()
            .map(LinkAddress::from_socket_addr)
            .collect();
        let link = PairLink::new(
            self.identity.fingerprint,
            secret,
            &self.host_name,
            port,
            addrs,
        );
        Some((pairing_sentence(self.pairing_lifetime, &code), link))
    }

    fn admit(&self, ip: IpAddr) -> bool {
        let mut a = Self::lock(&self.admission);
        a.admit(ip, now())
    }

    fn admitted(&self, ip: IpAddr, failed: bool) {
        let mut a = Self::lock(&self.admission);
        if let Some(line) = a.admitted(ip, failed, now()) {
            eprintln!("{line}");
        }
    }
}

pub fn bind(addr: SocketAddr) -> Result<(TcpListener, Door), String> {
    let door = Door::for_bind(addr.ip())
        .ok_or_else(|| format!("{addr}: refusing to listen on a wildcard or public address"))?;
    let listener = TcpListener::bind(addr).map_err(|e| format!("{addr}: {e}"))?;
    Ok((listener, door))
}

pub type Listening = (TcpListener, Door, SocketAddr);

pub fn listen(advertises: bool, asked: &[SocketAddr]) -> Result<Vec<Listening>, String> {
    let (binds, line) = listen_addresses(variable(TEST_LOOPBACK).as_deref(), advertises, asked);
    if let Some(line) = line {
        println!("{line}");
    }
    let mut listeners = Vec::new();
    for addr in binds {
        let (listener, door) = bind(addr)?;
        let bound = listener.local_addr().map_err(|e| e.to_string())?;
        println!("Listening on {bound} ({door:?}).");
        listeners.push((listener, door, bound));
    }
    Ok(listeners)
}

fn flush_pending_remote_on_unlocked(
    shared: &Shared,
    pending: &mut crate::platform::remote_input::RemoteHeld,
) -> bool {
    if pending.is_empty() {
        return true;
    }
    if shared.lock_state("remote control release") != LockState::Unlocked {
        return false;
    }
    shared.platform.release_remote(pending) && pending.is_empty()
}

const SIGNAL_WATCH: Duration = Duration::from_millis(20);
const SIGNAL_PATIENCE: Duration = Duration::from_secs(1);

pub fn run(shared: Arc<Shared>, configs: Arc<TlsConfigs>, doors: Vec<(TcpListener, Door)>) {
    crate::exit_signal::install();
    let mut threads = Vec::new();
    for (listener, door) in doors {
        let (s, c) = (shared.clone(), configs.clone());
        threads.push(std::thread::spawn(move || serve(s, c, listener, door)));
    }
    let mut darkened = false;
    while !threads.iter().all(|t| t.is_finished()) {
        if let Some(sig) = crate::exit_signal::caught() {
            shared.leave();
            crate::exit_signal::die(sig);
        }
        shared.tick_pending_remote_releases();
        update_privacy(
            &mut Shared::lock(&shared.privacy),
            shared.platform.as_ref(),
            || shared.lock_state("privacy timer"),
            &mut darkened,
            Instant::now(),
        );
        std::thread::sleep(SIGNAL_WATCH);
    }
    for t in threads {
        let _ = t.join();
    }
}

fn update_privacy(
    privacy: &mut panespan_core::privacy::Privacy,
    platform: &dyn Platform,
    lock_state: impl FnOnce() -> LockState,
    darkened: &mut bool,
    now: Instant,
) {
    if !privacy.options.lock && !privacy.options.darken {
        return;
    }
    let local = *darkened && platform.privacy_local_input();
    if privacy.tick_state(now, lock_state(), local) {
        platform.lock_workstation();
    }
    if *darkened != privacy.darkened {
        match platform.set_privacy_darken(privacy.darkened) {
            Ok(()) => *darkened = privacy.darkened,
            Err(e) => eprintln!("Could not update the privacy overlay: {e}"),
        }
    }
}

fn serve(shared: Arc<Shared>, configs: Arc<TlsConfigs>, listener: TcpListener, door: Door) {
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let Ok(peer) = stream.peer_addr() else {
            continue;
        };
        let ip = peer.ip().to_canonical();
        if !shared.test_origin.admits(door, ip) || !shared.admit(ip) {
            continue;
        }
        let (shared, configs) = (shared.clone(), configs.clone());
        std::thread::spawn(move || connection(&shared, &configs, stream, ip, door));
    }
}

fn connection(
    shared: &Arc<Shared>,
    configs: &TlsConfigs,
    stream: TcpStream,
    ip: IpAddr,
    door: Door,
) {
    let _ = stream.set_nodelay(true);
    let conn = handshake(&stream, configs, door);
    shared.admitted(ip, conn.is_none());
    let Some((conn, alpn)) = conn else { return };
    let result = if alpn == wire::PAIRING_ALPN {
        pairing(shared, conn, stream, ip, door)
    } else {
        session(shared, conn, stream)
    };
    if let Err(e) = result {
        eprintln!("{ip}: connection ended: {e}");
    }
}

fn handshake(
    stream: &TcpStream,
    configs: &TlsConfigs,
    door: Door,
) -> Option<(ServerConnection, Vec<u8>)> {
    let ip = stream
        .peer_addr()
        .map(|a| a.ip().to_canonical().to_string())
        .unwrap_or_else(|_| "unknown".into());
    let deadline = Instant::now() + HANDSHAKE_DEADLINE;
    let mut sock = crate::stream_io::SocketDeadline::until(stream, deadline, WRITE_TIMEOUT).ok()?;
    let mut acceptor = Acceptor::default();
    let accepted = loop {
        deadline.checked_duration_since(Instant::now())?;
        if acceptor.read_tls(&mut sock).ok()? == 0 {
            return None;
        }
        match acceptor.accept() {
            Ok(Some(a)) => break a,
            Ok(None) => {}
            Err((_, mut alert)) => {
                let _ = alert.write_all(&mut sock);
                return None;
            }
        }
    };
    let offers_pairing = accepted
        .client_hello()
        .alpn()
        .is_some_and(|mut a| a.any(|p| p == wire::PAIRING_ALPN));
    let offers_session = accepted
        .client_hello()
        .alpn()
        .is_some_and(|mut a| a.any(|p| p == wire::SESSION_ALPN));
    let pairing_only = offers_pairing && !offers_session;
    let config = if pairing_only && door.allows_pairing() {
        configs.pairing.clone()
    } else if offers_session {
        configs.session.clone()
    } else {
        if pairing_only && !door.allows_pairing() {
            eprintln!("Pairing refused ({ip}): pairing is only allowed on the local network.");
        }
        configs.paired.clone()
    };
    let mut conn = accepted.into_connection(config).map_err(|(_, _)| ()).ok()?;
    while conn.is_handshaking() {
        if deadline.checked_duration_since(Instant::now()).is_none() {
            if pairing_only {
                eprintln!("Pairing refused ({ip}): TLS handshake timed out.");
            }
            return None;
        }
        if conn.complete_io(&mut sock).is_err() {
            let _ = conn.write_tls(&mut sock);
            if pairing_only && door.allows_pairing() {
                eprintln!(
                    "Pairing refused ({ip}): TLS handshake failed (device key rejected or removed)."
                );
            }
            return None;
        }
    }
    let alpn = conn.alpn_protocol()?.to_vec();

    if alpn == wire::PAIRING_ALPN && !door.allows_pairing() {
        eprintln!("Pairing refused ({ip}): pairing is only allowed on the local network.");
        return None;
    }
    Some((conn, alpn))
}

fn peer(conn: &ServerConnection) -> Option<Fingerprint> {
    tls::peer_fingerprint(conn.peer_certificates()?.first()?)
}

fn send(conn: &mut ServerConnection, sock: &TcpStream, bytes: &[u8]) -> io::Result<()> {
    send_checked(
        conn,
        deadline_writer(sock)?,
        bytes,
        Instant::now() + WRITE_TIMEOUT,
        || true,
    )
    .map(|_| ())
}

fn deadline_writer(sock: &TcpStream) -> io::Result<crate::stream_io::SocketDeadline<'_>> {
    crate::stream_io::SocketDeadline::until(sock, Instant::now() + WRITE_TIMEOUT, WRITE_TIMEOUT)
}

fn send_checked(
    conn: &mut ServerConnection,
    mut sock: impl Write,
    bytes: &[u8],
    deadline: Instant,
    eligible: impl Fn() -> bool,
) -> io::Result<bool> {
    let check = || {
        if eligible() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "session or message no longer eligible during transmission",
            ))
        }
    };

    if !eligible() {
        return Ok(false);
    }
    let mut rest = bytes;

    loop {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let n = conn.writer().write(rest)?;
        rest = &rest[n..];
        while conn.wants_write() {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match conn.write_tls(&mut sock) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) && Instant::now() < deadline => {}
                Err(e) => return Err(e),
            }

            if conn.wants_write() {
                check()?;
            }
        }
        if rest.is_empty() {
            return Ok(true);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "the TLS session took no data",
            ));
        }
        check()?;
    }
}

fn close(conn: &mut ServerConnection, sock: &TcpStream) {
    conn.send_close_notify();
    let Ok(mut sock) = deadline_writer(sock) else {
        return;
    };
    while conn.wants_write() {
        if conn.write_tls(&mut sock).is_err() {
            break;
        }
    }
}

fn receive(
    conn: &mut ServerConnection,
    mut sock: &TcpStream,
    reader: &mut Reader,
) -> io::Result<bool> {
    match conn.read_tls(&mut sock) {
        Ok(0) => return Ok(false),
        Ok(_) => {}

        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) => {}
        Err(e) => return Err(e),
    }
    let state = conn.process_new_packets().map_err(io::Error::other)?;
    let mut left = state.plaintext_bytes_to_read();
    let mut buf = [0u8; 16 * 1024];
    while left > 0 {
        let n = conn.reader().read(&mut buf)?;
        if n == 0 {
            break;
        }
        reader.push(&buf[..n]);
        left -= n.min(left);
    }
    if conn.wants_write() {
        let mut writer = deadline_writer(sock)?;
        while conn.wants_write() {
            conn.write_tls(&mut writer)?;
        }
    }
    Ok(!state.peer_has_closed())
}

fn pairing(
    shared: &Shared,
    mut conn: ServerConnection,
    stream: TcpStream,
    ip: IpAddr,
    door: Door,
) -> io::Result<()> {
    let device = peer(&conn).ok_or_else(|| io::Error::other("no client key"))?;
    let mut reader = Reader::new(wire::MAX_PAIRING_PAYLOAD);
    stream.set_read_timeout(Some(POLL))?;
    let deadline = Instant::now() + PAIR_REQUEST_DEADLINE;
    let payload = loop {
        if Instant::now() > deadline {
            eprintln!("Pairing refused ({ip}): device did not send a pairing request in time.");
            return Ok(());
        }
        if !receive(&mut conn, &stream, &mut reader)? {
            return Ok(());
        }
        match reader.next() {
            Err(_) => {
                eprintln!("Pairing refused ({ip}): invalid or oversized pairing request.");
                return Ok(());
            }
            Ok(Some((h, p))) if h.kind == kind::PAIR_REQUEST => break p,
            Ok(Some(_)) => {
                eprintln!("Pairing refused ({ip}): unexpected message on pairing connection.");
                return Ok(());
            }
            Ok(None) => {}
        }
    };
    let (result, refusal) = judge_pair_detailed(shared, &payload, &device, ip, door);
    if let Some(line) = refusal {
        eprintln!("{line}");
    }
    let bytes = serde_json::to_vec(&result).map_err(io::Error::other)?;
    send(
        &mut conn,
        &stream,
        &wire::message(kind::PAIR_RESULT, now(), false, &bytes),
    )?;
    close(&mut conn, &stream);
    Ok(())
}

pub const OFF_CONSOLE_REASON: &str =
    "this PC is in a Remote Desktop session. Sign in at the PC itself, or turn on Allow over Remote Desktop.";

fn lock_refusal_line(ip: IpAddr, lock: LockState) -> String {
    match lock {
        LockState::OffConsole => format!("Pairing refused ({ip}): {OFF_CONSOLE_REASON}"),
        LockState::Locked | LockState::Unlocked => {
            format!("Pairing refused ({ip}): this PC is locked.")
        }
    }
}

fn judge_pair_detailed(
    shared: &Shared,
    payload: &[u8],
    device: &Fingerprint,
    ip: IpAddr,
    door: Door,
) -> (PairResult, Option<String>) {
    let Ok(request) = serde_json::from_slice::<PairRequest>(payload) else {
        return (
            PairResult::refused("closed"),
            Some(format!(
                "Pairing refused ({ip}): malformed pairing request."
            )),
        );
    };
    if request.v != 1 {
        return (
            PairResult::refused("closed"),
            Some(format!(
                "Pairing refused ({ip}): unsupported pairing protocol version."
            )),
        );
    }
    if !door.allows_pairing() {
        return (
            PairResult::refused("closed"),
            Some(format!(
                "Pairing refused ({ip}): pairing is only allowed on the local network."
            )),
        );
    }

    match shared.peer_status(device) {
        Some(PeerStatus::Paired) | Some(PeerStatus::Unknown) => {}
        Some(PeerStatus::Revoked) => {
            return (
                PairResult::refused("closed"),
                Some(format!(
                    "Pairing refused ({ip}): this device was removed; restore its key to pair again."
                )),
            );
        }
        None => {
            return (
                PairResult::refused("closed"),
                Some(format!(
                    "Pairing refused ({ip}): trust store could not be read."
                )),
            );
        }
    }
    let t = now();
    let lock = shared.lock_state("a pairing request");
    match request.method.as_str() {
        "cancel" => return (PairResult::refused("closed"), None),
        "ask" => {
            if lock != LockState::Unlocked {
                return (
                    PairResult::refused("locked"),
                    Some(lock_refusal_line(ip, lock)),
                );
            }
            let open = Shared::lock(&shared.window).is_open(t);
            return if open {
                (PairResult::refused("shown"), None)
            } else {
                (
                    PairResult::refused("openOnMac"),
                    Some(format!(
                        "Pairing refused ({ip}): pairing is not open. Click Pair a device first."
                    )),
                )
            };
        }
        _ => {}
    }
    if lock != LockState::Unlocked {
        return (
            PairResult::refused("locked"),
            Some(lock_refusal_line(ip, lock)),
        );
    }
    let verdict = Shared::lock(&shared.window).try_proof(
        &request.method,
        &request.proof,
        device,
        &shared.identity.fingerprint,
        &ip.to_string(),
        t,
    );
    match verdict {
        Verdict::Accept { proof_m, method } => {
            let name = safe_label(&request.name, 64);
            let record = PairedDevice {
                fingerprint: b64url(device),
                name: if name.is_empty() {
                    "Device".into()
                } else {
                    name.clone()
                },
                model: request.model.as_deref().map(|m| safe_label(m, 64)),
                paired_at: t,
                method: method.into(),
            };
            match shared.store.add_paired(record) {
                Ok(true) => {
                    println!("Paired {name} ({}).", &b64url(device)[..10]);
                    (
                        PairResult {
                            ok: true,
                            proof: Some(b64url(&proof_m)),
                            mac_id: Some(shared.identity.mac_id()),
                            name: Some(shared.host_name.clone()),
                            recognition_key: Some(b64url(&shared.identity.recognition_key)),
                            ..Default::default()
                        },
                        None,
                    )
                }
                Ok(false) => (
                    PairResult::refused("closed"),
                    Some(format!(
                        "Pairing refused ({ip}): this device was removed; restore its key to pair again."
                    )),
                ),
                Err(e) => {
                    eprintln!("Pairing not saved: {e}");
                    (
                        PairResult::refused("closed"),
                        Some(format!(
                            "Pairing refused ({ip}): could not save the paired device."
                        )),
                    )
                }
            }
        }
        Verdict::Reject { tries_left } => {
            let noun = if tries_left == 1 { "try" } else { "tries" };
            let why = if request.method == "qr" {
                format!("Pairing refused ({ip}): QR proof mismatch ({tries_left} {noun} left).")
            } else {
                format!("Pairing refused ({ip}): wrong code ({tries_left} {noun} left).")
            };
            (
                PairResult {
                    tries_left: Some(tries_left),
                    ..PairResult::refused("code")
                },
                Some(why),
            )
        }
        Verdict::Busy { retry_after } => (
            PairResult {
                retry_after: Some((retry_after * 10.0).ceil() / 10.0),
                ..PairResult::refused("busy")
            },
            Some(format!(
                "Pairing refused ({ip}): too many attempts; wait a few seconds and try again."
            )),
        ),
        Verdict::Closed { reason } => {
            let why = match reason {
                "expired" => format!("Pairing refused ({ip}): the pairing window expired."),
                "stopped" => {
                    format!("Pairing refused ({ip}): too many wrong codes; pairing closed.")
                }
                _ => format!("Pairing refused ({ip}): pairing window is closed."),
            };
            (PairResult::refused(reason), Some(why))
        }
    }
}

fn virtual_desktop_refusal(paired: bool) -> &'static str {
    if paired {
        panespan_core::messages::VIRTUAL_DESKTOP_UNAVAILABLE
    } else {
        "Virtual desktop settings require a paired session"
    }
}

fn hdr_refusal(word: &str, paired: bool) -> Option<String> {
    if !paired {
        return Some("Color settings require a paired session".into());
    }
    if panespan_core::messages::HdrChoice::parse(word).is_none() {
        let shown = panespan_core::messages::safe_label(word, 16);
        return Some(format!("Color setting {shown:?} is not recognized"));
    }
    if word != panespan_core::messages::HdrChoice::Off.as_str() {
        return Some("HDR streaming is not available on this Windows host".into());
    }
    None
}

pub struct Mailbox {
    session_live: Arc<AtomicBool>,
    finished: AtomicBool,
    stop_reason: Mutex<Option<SinkStopReason>>,
    slot: Mutex<MailboxState>,
    ready: Condvar,
}

#[derive(Default)]
struct MailboxState {
    home: Option<panespan_core::pacing::HomePacing>,
    away_frame_at: Option<Instant>,
    away_in_flight: Option<(Instant, usize, bool)>,
    away_drain_since: Option<Instant>,
    recovery_requests: panespan_core::pacing::RecoveryRequests,
    queue: VecDeque<(AccessUnit, bool)>,

    paced_stream: bool,
    bootstrap_in_flight: bool,
    parameter_sets: Option<Vec<Vec<u8>>>,
    frame: Option<AccessUnit>,
    has_keyframe: bool,
    want_key: bool,
    took_first_frame: bool,
    dropped: u64,
}

fn video_bytes(unit: &AccessUnit) -> usize {
    unit.payload.len()
        + unit
            .parameter_sets
            .iter()
            .flatten()
            .map(Vec::len)
            .sum::<usize>()
        + wire::HEADER_LEN
}

impl VideoSink for Mailbox {
    fn allowed(&self) -> bool {
        !self.is_finished()
    }
    fn frame(&self, mut unit: AccessUnit, blank: bool) {
        let mut s = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_finished() || blank {
            return;
        }
        let following_first =
            s.bootstrap_in_flight && s.has_keyframe && !unit.is_keyframe && s.frame.is_none();
        let MailboxState {
            home,
            parameter_sets,
            paced_stream,
            queue,
            recovery_requests,
            dropped,
            ..
        } = &mut *s;
        if let Some(home) = home.as_mut().filter(|_| *paced_stream || following_first) {
            let independent = unit.is_keyframe && unit.parameter_sets.is_some();
            if let Some(sets) = &unit.parameter_sets {
                *parameter_sets = Some(sets.clone());
            } else if unit.is_keyframe {
                unit.parameter_sets.clone_from(parameter_sets);
            }
            let bytes = video_bytes(&unit);
            let now = Instant::now();
            if unit.is_keyframe {
                recovery_requests.keyframe(now);
            }
            let admitted = home.admit(unit.is_keyframe, unit.parameter_sets.is_some(), bytes, now);
            if admitted {
                queue.push_back((unit, independent));
                self.ready.notify_one();
            } else {
                *dropped = dropped.saturating_add(1);
            }
            if *paced_stream {
                s.has_keyframe = admitted;
            }
            return;
        }
        if s.home.is_some() && (!unit.is_keyframe || unit.parameter_sets.is_none()) {
            s.has_keyframe = false;
            s.want_key = true;
            s.dropped = s.dropped.saturating_add(1);
            return;
        }
        if let Some(waiting) = &s.frame {
            let keep_first =
                !s.took_first_frame && waiting.is_keyframe && waiting.parameter_sets.is_some();
            s.has_keyframe = false;
            s.dropped = s.dropped.saturating_add(1);
            if keep_first {
                s.want_key = true;
                return;
            }
        }
        if !s.has_keyframe && !unit.is_keyframe {
            s.frame = None;
            s.away_frame_at = None;
            s.away_drain_since = None;
            s.want_key = true;
            s.dropped = s.dropped.saturating_add(1);
            return;
        }
        s.has_keyframe = true;
        if s.home.is_none() {
            let now = Instant::now();
            s.away_frame_at = Some(now);
            s.away_drain_since.get_or_insert(now);
        }
        s.frame = Some(unit);
        self.ready.notify_one();
    }
    fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst) || !self.session_live.load(Ordering::SeqCst)
    }
    fn stop_reason(&self) -> Option<SinkStopReason> {
        if let Some(reason) = *Shared::lock(&self.stop_reason) {
            return Some(reason);
        }
        if !self.session_live.load(Ordering::SeqCst) {
            return Some(SinkStopReason::Retired(CaptureRetirement::SessionEnded));
        }
        None
    }
    fn finished(&self) {
        self.finished.store(true, Ordering::SeqCst);
        let mut s = Shared::lock(&self.slot);
        s.frame = None;
        s.away_frame_at = None;
        s.away_drain_since = None;
        s.away_in_flight = None;
        s.queue.clear();
    }
}

impl Mailbox {
    fn new(session_live: Arc<AtomicBool>) -> Self {
        Self {
            session_live,
            finished: AtomicBool::new(false),
            stop_reason: Mutex::new(None),
            slot: Mutex::default(),
            ready: Condvar::new(),
        }
    }

    fn stop_with(&self, reason: SinkStopReason) {
        if !self.finished.load(Ordering::SeqCst) {
            let mut slot = Shared::lock(&self.stop_reason);
            slot.get_or_insert(reason);
        }
        self.finished();
    }

    fn clipboard_ready(&self) -> bool {
        let slot = Shared::lock(&self.slot);
        let frame = slot.frame.as_ref();
        let (in_flight_bytes, key_in_flight) = slot
            .away_in_flight
            .map_or((0, false), |(_, bytes, key)| (bytes, key));
        let bytes = frame.map_or(0, video_bytes).saturating_add(in_flight_bytes);
        !key_in_flight
            && !frame.is_some_and(|f| f.is_keyframe)
            && slot
                .home
                .as_ref()
                .map_or(bytes <= 64 * 1024, |h| h.clipboard_ready(bytes))
    }

    fn catalog_busy(&self) -> bool {
        let slot = Shared::lock(&self.slot);
        slot.frame.is_some()
            || !slot.queue.is_empty()
            || slot.away_in_flight.is_some()
            || slot.want_key
    }

    fn backlog_expired(&self, started: Instant, now: Instant) -> bool {
        let slot = Shared::lock(&self.slot);
        if let Some(home) = &slot.home {
            return home.should_disconnect(started, now);
        }
        panespan_core::pacing::backlog_expired(
            true,
            now.duration_since(started),
            slot.away_drain_since.map(|t| now.duration_since(t)),
            slot.away_in_flight
                .map(|(at, _, _)| at)
                .or(slot.away_frame_at)
                .map_or(Duration::ZERO, |t| now.duration_since(t)),
        )
    }

    fn defer_for_host_wait(&self, waited: Duration, now: Instant) {
        let mut slot = Shared::lock(&self.slot);
        if let Some(home) = &mut slot.home {
            home.defer_for_host_wait(waited, now);
        }
        if let Some(since) = slot.away_drain_since.as_mut() {
            *since = (*since + waited).min(now);
        }
        if let Some(at) = slot.away_frame_at.as_mut() {
            *at = (*at + waited).min(now);
        }
    }

    fn take(&self) -> (Option<AccessUnit>, bool) {
        let mut s = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if s.paced_stream {
            let MailboxState {
                home,
                recovery_requests,
                queue,
                ..
            } = &mut *s;
            let ask =
                home.as_mut()
                    .unwrap()
                    .request_due(Instant::now(), recovery_requests, false, false);
            return (queue.pop_front().map(|(unit, _)| unit), ask);
        }
        let mut frame = s.frame.take();
        s.away_in_flight = s
            .away_frame_at
            .take()
            .zip(frame.as_ref())
            .map(|(at, f)| (at, video_bytes(f), f.is_keyframe));
        if let (Some(home), Some(unit)) = (&mut s.home, &frame) {
            if !home.admit(true, true, video_bytes(unit), Instant::now()) {
                frame = None;
                s.want_key = true;
            }
        }
        s.bootstrap_in_flight = s.home.is_some() && frame.is_some();
        if s.bootstrap_in_flight {
            s.parameter_sets
                .clone_from(&frame.as_ref().unwrap().parameter_sets);
        }
        if s.home.is_none() {
            s.took_first_frame |= frame.is_some();
        }
        (frame, std::mem::take(&mut s.want_key))
    }

    fn away_frame_deadline(&self) -> Option<Instant> {
        Shared::lock(&self.slot)
            .away_in_flight
            .map(|(at, _, _)| at + panespan_core::pacing::AWAY_FRAME_CEILING)
    }

    fn dropped(&self) -> u64 {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).dropped
    }

    fn frame_sent(&self, now: Instant) -> io::Result<()> {
        let mut slot = Shared::lock(&self.slot);
        if slot
            .away_in_flight
            .is_some_and(|(at, _, _)| now >= at + panespan_core::pacing::AWAY_FRAME_CEILING)
        {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "away frame exceeded backlog limit",
            ));
        }
        slot.away_in_flight = None;
        slot.away_drain_since = slot.away_frame_at.map(|_| Instant::now());
        slot.bootstrap_in_flight = false;
        if let Some(home) = &mut slot.home {
            home.taken(Instant::now());
            if !slot.paced_stream && slot.has_keyframe && slot.frame.is_none() {
                slot.paced_stream = true;
            } else if !slot.paced_stream {
                slot.queue.clear();
                slot.home = Some(Default::default());
            }
        }
        Ok(())
    }

    fn frame_withheld(&self) {
        let mut s = Shared::lock(&self.slot);
        s.away_in_flight = None;
        if s.paced_stream {
            let replacement = s.queue.iter().position(|(_, independent)| *independent);
            s.has_keyframe &= replacement.is_some_and(|i| i + 1 == s.queue.len());
            s.frame = replacement
                .and_then(|i| s.queue.remove(i))
                .map(|(unit, _)| unit);
            s.paced_stream = false;
        }
        if s.home.is_some() {
            s.bootstrap_in_flight = false;
            s.queue.clear();
            s.parameter_sets = None;
            s.home = Some(Default::default());
        }

        s.frame = s
            .frame
            .take()
            .filter(|unit| unit.is_keyframe && unit.parameter_sets.is_some());
        if s.frame.is_none() {
            s.away_frame_at = None;
            s.away_drain_since = None;
        }
        s.has_keyframe &= s.frame.is_some();
        s.took_first_frame = false;
        s.want_key = true;
    }
}

struct Fits {
    platform: Arc<dyn Platform>,
    records: HashMap<u32, FitRecord>,

    open: Option<Arc<AtomicUsize>>,
}

impl Fits {
    fn new(shared: &Shared) -> Self {
        shared.ledgers.fetch_add(1, Ordering::SeqCst);
        Self {
            platform: shared.platform.clone(),
            records: HashMap::new(),
            open: Some(shared.ledgers.clone()),
        }
    }

    fn close(&mut self) {
        self.restore(None);
        if let Some(ledgers) = self.open.take() {
            ledgers.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn fitted(
        &mut self,
        id: u32,
        before: panespan_core::input::Rect,
        after: panespan_core::input::Rect,
        asked: (i32, i32),
        dpi: u32,
    ) {
        let record = FitRecord::fitted(self.records.remove(&id), before, after, asked, dpi);
        self.records.insert(id, record);
    }

    fn restore(&mut self, keep: Option<u32>) -> bool {
        let platform = &self.platform;
        let mut put_back = false;
        self.records.retain(|id, record| {
            if Some(*id) == keep {
                return true;
            }
            let outcome = platform.restore_window(*id, record);

            let _ = writeln!(io::stdout(), "Fitted window's way back: {outcome:?}.");
            put_back |= outcome == RestoreOutcome::Restored;
            false
        });
        put_back
    }
}

impl Drop for Fits {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Default)]
struct RecordingNotice {
    said: bool,
    active: bool,
    changes: u64,
    last_line: Option<Instant>,
}

impl RecordingNotice {
    fn report(&mut self, active: bool, now: Instant) -> Option<String> {
        if self.active != active {
            self.active = active;
            self.changes = self.changes.saturating_add(1);
        }
        if self.changes == 0
            || self
                .last_line
                .is_some_and(|at| now.duration_since(at) < Duration::from_secs(10))
        {
            return None;
        }
        self.last_line = Some(now);
        Some(self.line(if active {
            "recording started"
        } else {
            "recording stopped"
        }))
    }
    fn line(&mut self, event: &str) -> String {
        let held = self
            .changes
            .saturating_sub(u64::from(self.said != self.active));
        self.said = self.active;
        self.changes = 0;
        if held == 0 {
            event.into()
        } else {
            let noun = if held == 1 { "change" } else { "changes" };
            format!("{event} ({held} more {noun} since the last line)")
        }
    }
    fn close(&mut self) -> Option<String> {
        let line = if self.active {
            Some(self.line("peer disconnected while recording"))
        } else if self.changes > 0 {
            Some(self.line("recording stopped"))
        } else {
            None
        };
        *self = Self::default();
        line
    }
}

struct Session<'a> {
    files: crate::files_store::FileStore,
    peer_files: Option<i64>,
    peer_stats: Option<i64>,
    peer_connection_test: Option<i64>,
    peer_hdr: Option<i64>,
    stats_subscribed: bool,
    last_mac_stats: Option<Instant>,
    stats_sent_baseline: u64,
    stats_dropped_baseline: u64,
    device_takes: panespan_core::messages::DeviceTakes,
    connection_test: panespan_core::messages::ConnectionTestTurn,
    last_unlock_refusal_logged: Option<Instant>,
    files_paired: bool,
    audio: crate::server_audio::SessionAudio,

    shared: &'a Shared,
    conn: ServerConnection,
    sock: &'a TcpStream,
    device: Fingerprint,
    mailbox: Arc<Mailbox>,
    video: Option<Box<dyn VideoStream>>,
    active: Source,
    resume_target: Option<CaptureTarget>,
    selected_monitor: Option<String>,
    known_monitors: Vec<MonitorStop>,
    next_display_arrivals: VecDeque<Instant>,
    startup_request_incomplete: bool,
    reader: Reader,
    requests: VecDeque<(wire::Header, Vec<u8>, LockState)>,
    known_windows: Vec<WindowEntry>,
    catalog_dirty: bool,
    lock: LockState,
    repeat: panespan_core::key_repeat::KeyRepeat,
    last_word: Instant,
    gate: InputGate,
    parameter_sets: Option<Vec<u8>>,
    last_keyframe_request: Option<Instant>,
    cursor_shape: Option<CursorShape>,
    pointer: Option<MacPointer>,
    inputs_read: i64,
    pointer_error_logged: Option<Instant>,
    pointer_control: crate::platform::remote_input::PointerControl,

    remote_guard: RemoteGuard,
    viewport: Option<Viewport>,

    fits: Fits,

    bitrate: u32,
    fps: u32,
    client_fps: u32,
    capture_scale: u32,
    restart: panespan_core::capture_restart::CaptureRestart,
    retry_target: Option<CaptureTarget>,

    capture_failure: Option<&'static str>,
    diag: crate::platform::capture_diag::SessionDiag,

    away: bool,
    recording: RecordingNotice,
    client_stats: Option<ClientStats>,
    last_client_stats: Option<Instant>,
    refused_logged: Option<Instant>,

    clipboard: ClipboardAdapter,
    clipboard_effects: Arc<AtomicBool>,

    window_copy_bound: Option<(u32, u64)>,

    image_subscriber: Option<Arc<ImageSubscriber>>,
    session_copy_seen: Option<Option<(u32, u64)>>,

    clipboard_offered: bool,
    apps_effects: Arc<AtomicU64>,
    session_live: Arc<AtomicBool>,
    window_command_effects: Arc<AtomicU64>,
    window_command_arrivals: VecDeque<Instant>,
    catalog_effects: Arc<AtomicU64>,
    thumbnail_schedule: ThumbnailSchedule,
    thumbnail_job: Option<PendingThumbnail>,
    catalog_ready: bool,
    catalog_hold: panespan_core::pacing::CatalogHold,
    catalog_hold_origin: Instant,
    handed_wire_bytes: usize,
}

struct RemoteGuard {
    shared: Arc<Shared>,
    owner: usize,
}

impl RemoteGuard {
    fn new(shared: &Arc<Shared>, session_live: &Arc<AtomicBool>) -> Self {
        Self {
            shared: Arc::clone(shared),
            owner: Arc::as_ptr(session_live) as usize,
        }
    }
}

impl Drop for RemoteGuard {
    fn drop(&mut self) {
        if self.shared.has_remote_held() {
            let _ = self.shared.retire_session_remote_held(self.owner);
        }
    }
}

struct PendingThumbnail {
    window: WindowEntry,
    permit: CatalogPermit,
    job: Box<dyn ThumbnailJob>,
}

impl Drop for PendingThumbnail {
    fn drop(&mut self) {
        self.permit.cancel();
        self.job.cancel();
    }
}

fn current_catalog(shared: &Shared, cause: &str) -> (LockState, Vec<WindowEntry>) {
    let mut lock = shared.lock_state(cause);
    if lock == LockState::Unlocked {
        let windows = shared.platform.windows();
        lock = shared.lock_state(cause);
        if lock == LockState::Unlocked {
            return (lock, windows);
        }
    }
    (lock, Vec::new())
}

fn window_eligible(shared: &Shared, source: Source) -> bool {
    let Source::Window(id) = source else {
        return false;
    };
    current_catalog(shared, "the selected window")
        .1
        .iter()
        .any(|w| w.id == id)
}

fn ordered_monitors(shared: &Shared) -> Vec<MonitorStop> {
    if !shared.desktop_enabled {
        return Vec::new();
    }
    let stops = shared.platform.monitors();
    if stops.iter().filter(|stop| stop.primary).count() != 1 {
        return Vec::new();
    }
    order_monitor_stops(stops)
}

fn current_sources(
    shared: &Shared,
    cause: &str,
) -> (LockState, Vec<WindowEntry>, Vec<MonitorStop>) {
    let lock = shared.lock_state(cause);
    if lock != LockState::Unlocked {
        return (lock, Vec::new(), Vec::new());
    }
    let windows = shared.platform.windows();
    let monitors = ordered_monitors(shared);
    let lock = shared.lock_state(cause);
    if lock == LockState::Unlocked {
        (lock, windows, monitors)
    } else {
        (lock, Vec::new(), Vec::new())
    }
}

fn monitor_eligible(shared: &Shared, expected: Option<&MonitorStop>) -> bool {
    expected.is_some_and(|stop| {
        shared.lock_state("the selected display") == LockState::Unlocked
            && ordered_monitors(shared).contains(stop)
            && shared.lock_state("the selected display") == LockState::Unlocked
    })
}

fn source_eligible(shared: &Shared, source: Source, expected: Option<&MonitorStop>) -> bool {
    match source {
        Source::Desktop => monitor_eligible(shared, expected),
        source => window_eligible(shared, source),
    }
}

fn capture_socket_ready(socket: &TcpStream) -> io::Result<bool> {
    socket.set_nonblocking(true)?;
    let peeked = socket.peek(&mut [0]);
    socket.set_nonblocking(false)?;
    match peeked {
        Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

fn supersedes_in_flight_source(message_kind: u8) -> bool {
    matches!(
        message_kind,
        kind::SELECT_SOURCE | kind::NEXT_DISPLAY | kind::LAUNCH_APP
    )
}

fn wait_for_live_window_command<T: Send>(
    socket: &TcpStream,
    permit: WindowCommandPermit,
    operation: impl FnOnce() -> T + Send,
) -> io::Result<T> {
    use std::sync::mpsc::{channel, RecvTimeoutError};

    let old_timeout = socket.read_timeout()?;
    socket.set_read_timeout(Some(SESSION_WATCH))?;
    let monitor = || {
        let mut byte = [0u8; 1];
        match socket.peek(&mut byte) {
            Ok(0) => {
                permit.retire_session();
                false
            }
            Ok(_) => {
                permit.cancel();
                false
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                true
            }
            Err(_) => {
                permit.retire_session();
                false
            }
        }
    };
    monitor();
    let result = std::thread::scope(|scope| {
        let (done, response) = channel();
        scope.spawn(move || {
            let _ = done.send(operation());
        });
        loop {
            match response.recv_timeout(SESSION_WATCH) {
                Ok(value) => break Ok(value),
                Err(RecvTimeoutError::Disconnected) => {
                    break Err(io::Error::other("window command worker ended"));
                }
                Err(RecvTimeoutError::Timeout) => {
                    monitor();
                }
            }
        }
    });
    let restored = socket.set_read_timeout(old_timeout);
    match (result, restored) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CaptureWait {
    MonitorStart,
    WindowStart,
    Stop,
}

#[derive(Clone, Copy)]
enum Disclosure {
    Never,
    Session,
    Catalog,
    Settings,
    Video,
    Cursor,
    Black,
    File { allows_locked: bool },
    Clipboard { image: bool },
    Apps,
    Thumbnail(u32),
    Audio,
}

impl Session<'_> {
    fn effective_fps(&self) -> u32 {
        self.fps.min(self.client_fps)
    }

    fn encoder_bitrate(&self) -> u32 {
        let scaled = u64::from(self.bitrate) * u64::from(self.effective_fps()) / u64::from(FPS);
        u32::try_from(scaled).unwrap_or(u32::MAX)
    }

    fn restore_stream_settings(&mut self) {
        if !self.shared.platform.supports_stream_settings() {
            return;
        }
        let quality = Shared::lock(&self.shared.quality);
        let selected = quality.for_route(self.away);
        self.bitrate = selected.bitrate;
        self.capture_scale = selected.scale;
        self.fps = quality.max_fps;
    }

    fn active_target(&self) -> Option<CaptureTarget> {
        match self.active {
            Source::Window(id) => Some(CaptureTarget::Window(id)),
            Source::Desktop => self.selected_monitor.clone().map(CaptureTarget::Monitor),
            Source::None => None,
        }
    }

    fn desktop_list(&self) -> Option<DesktopList> {
        let stops = &self.known_monitors;
        if stops.len() < 2 {
            return None;
        }

        let index = match &self.selected_monitor {
            Some(key) => stops.iter().position(|stop| &stop.key == key)?,
            None => stops.iter().position(|stop| stop.primary)?,
        };
        Some(DesktopList {
            displays: u32::try_from(stops.len()).ok()?,
            display: (index + 1) as u32,
            names: stops.iter().map(|stop| stop.name.clone()).collect(),
        })
    }

    fn write(&mut self, k: u8, key: bool, payload: &[u8]) -> io::Result<()> {
        self.write_to(self.sock, k, key, payload).map(|_| ())
    }

    fn write_to(&mut self, sock: impl Write, k: u8, key: bool, payload: &[u8]) -> io::Result<bool> {
        if k == kind::HOST_SETTINGS && !self.shared.platform.supports_stream_settings() {
            return Ok(true);
        }
        let disclosure = match k {
            kind::PARAMETER_SETS | kind::FRAME => Disclosure::Video,
            kind::CURSOR_KIND | kind::CURSOR_SHAPE | kind::MAC_POINTER => Disclosure::Cursor,
            kind::WINDOW_LIST => Disclosure::Catalog,
            kind::HOST_SETTINGS => Disclosure::Settings,
            kind::CLIPBOARD => Disclosure::Clipboard { image: false },
            kind::APP_ICON | kind::APP_LIST | kind::APP_DATES => Disclosure::Apps,
            kind::THUMBNAIL => decode_thumbnail(payload)
                .map_or(Disclosure::Never, |(id, _)| Disclosure::Thumbnail(id)),
            kind::AUDIO => Disclosure::Audio,
            _ => Disclosure::Session,
        };
        self.deliver(sock, k, key, payload, disclosure)
    }

    fn deliver(
        &mut self,
        sock: impl Write,
        k: u8,
        key: bool,
        payload: &[u8],
        disclosure: Disclosure,
    ) -> io::Result<bool> {
        let bytes = wire::message(k, now(), key, payload);

        let platform = self.shared.platform.as_ref();
        let shared = self.shared;
        let expected = self
            .known_monitors
            .iter()
            .find(|stop| Some(&stop.key) == self.selected_monitor.as_ref());
        let media_eligible = || source_eligible(shared, self.active, expected);
        let eligible = || {
            let current = match disclosure {
                Disclosure::Never => false,
                Disclosure::Session => true,
                Disclosure::File { allows_locked } => {
                    allows_locked
                        || (self.lock == LockState::Unlocked
                            && shared.lock_state("a file reply") == LockState::Unlocked)
                }
                Disclosure::Video => {
                    !self.catalog_dirty
                        && !self.mailbox.is_finished()
                        && self.lock == LockState::Unlocked
                        && media_eligible()
                }
                Disclosure::Cursor => {
                    self.catalog_ready
                        && !self.catalog_dirty
                        && self.video.is_some()
                        && !self.mailbox.is_finished()
                        && self.lock == LockState::Unlocked
                        && media_eligible()
                }
                Disclosure::Black => shared.lock_state("the lock cover") != LockState::Unlocked,
                Disclosure::Catalog => {
                    let (lock, windows, monitors) = current_sources(shared, "the list");
                    lock == self.lock
                        && windows == self.known_windows
                        && monitors == self.known_monitors
                        && (self.active == Source::None || !self.mailbox.is_finished())
                }
                Disclosure::Settings => {
                    shared.lock_state("the settings") == self.lock
                        && (self.video.is_none()
                            || (!self.mailbox.is_finished() && media_eligible()))
                }
                Disclosure::Clipboard { image } => {
                    (!image || (shared.image_clipboard_enabled() && self.clipboard.takes_images()))
                        && self.shared.clipboard_open()
                        && self.clipboard_effects.load(Ordering::SeqCst)
                        && self.clipboard.opted_in()
                        && self.lock == LockState::Unlocked
                        && shared.lock_state("the clipboard") == LockState::Unlocked
                }
                Disclosure::Apps => {
                    self.shared.apps_enabled.load(Ordering::SeqCst)
                        && self.lock == LockState::Unlocked
                        && shared.lock_state("the apps") == LockState::Unlocked
                        && platform.apps_available()
                }
                Disclosure::Thumbnail(id) => {
                    let expected = self.known_windows.iter().find(|window| window.id == id);
                    let (lock, windows) = current_catalog(shared, "a thumbnail");
                    self.catalog_ready
                        && !self.catalog_dirty
                        && self.lock == LockState::Unlocked
                        && lock == LockState::Unlocked
                        && expected.is_some_and(|entry| windows.iter().any(|now| now == entry))
                }

                Disclosure::Audio => false,
            };
            if shared.desktop_enabled && capture_socket_ready(self.sock).is_err() {
                self.session_live.store(false, Ordering::SeqCst);
            }
            let status = self.shared.peer_status(&self.device);
            let trusted = match disclosure {
                Disclosure::File {
                    allows_locked: false,
                }
                | Disclosure::Clipboard { .. }
                | Disclosure::Apps
                | Disclosure::Thumbnail(_) => status == Some(PeerStatus::Paired),
                _ => self.shared.require_pairing.takes(status),
            };
            current && self.session_live.load(Ordering::SeqCst) && trusted
        };

        let other_message = !matches!(k, kind::FRAME | kind::PARAMETER_SETS);
        if other_message {
            if let Some(home) = Shared::lock(&self.mailbox.slot).home.as_mut() {
                home.other_message(bytes.len());
            }
        }
        let write_deadline = Instant::now() + WRITE_TIMEOUT;
        let frame_deadline = if other_message {
            None
        } else {
            self.mailbox.away_frame_deadline()
        };
        let result = if let Some(deadline) = frame_deadline {
            let deadline = deadline.min(write_deadline);
            let writer =
                crate::stream_io::SocketDeadline::until(self.sock, deadline, WRITE_TIMEOUT)?;
            send_checked(&mut self.conn, writer, &bytes, deadline, eligible)
        } else {
            send_checked(&mut self.conn, sock, &bytes, write_deadline, eligible)
        };
        if other_message {
            if let Some(home) = Shared::lock(&self.mailbox.slot).home.as_mut() {
                home.other_message(0);
            }
        }
        if matches!(result, Ok(true)) {
            self.handed_wire_bytes = self
                .handed_wire_bytes
                .saturating_add(panespan_core::pacing::CatalogHold::wire_bytes(bytes.len()));
        }
        if result.is_err() {
            let _ = self.sock.shutdown(Shutdown::Both);
        }
        result
    }

    fn refresh_sources(&mut self, cause: &str) -> io::Result<bool> {
        let mut changed = self.catalog_dirty;
        loop {
            let (lock, mut windows, monitors) = current_sources(self.shared, cause);
            self.keep_suspended_selection(lock, &mut windows);
            let stopped = self.video.as_ref().is_some_and(|v| v.stopped());
            let removed = (self.active != Source::None && (self.mailbox.is_finished() || stopped))
                || match self.active {
                    Source::Window(id) => !windows.iter().any(|w| w.id == id),
                    Source::Desktop => !self
                        .known_monitors
                        .iter()
                        .find(|stop| Some(&stop.key) == self.selected_monitor.as_ref())
                        .is_some_and(|previous| monitors.contains(previous)),
                    Source::None => false,
                };
            if removed {
                let target = self.active_target();
                let stop_reason = if lock != LockState::Unlocked {
                    if !self.shared.platform.stop_capture_on_lock() {
                        if let Some(target) = target {
                            self.resume_target = Some(target);
                        }
                    }
                    if let Some(video) = &self.video {
                        video.set_blank(true);
                    }
                    SinkStopReason::ActiveFailure(ActiveStopReason::Locked(lock))
                } else if target.is_some()
                    && self.capture_failure.is_none()
                    && self.session_live.load(Ordering::SeqCst)
                {
                    let present = match self.active {
                        Source::Window(id) => windows.iter().any(|w| w.id == id),
                        Source::Desktop => self
                            .known_monitors
                            .iter()
                            .find(|stop| Some(&stop.key) == self.selected_monitor.as_ref())
                            .is_some_and(|previous| monitors.contains(previous)),
                        Source::None => false,
                    };
                    if present {
                        self.retry_target = target;
                        self.schedule_retry();
                        SinkStopReason::ActiveFailure(ActiveStopReason::CaptureFailed)
                    } else {
                        self.diag
                            .record_failure_detail("refresh_sources: target vanished from catalog");
                        self.capture_failure = Some("targetLost");
                        SinkStopReason::ActiveFailure(ActiveStopReason::TargetUnavailable)
                    }
                } else if !self.session_live.load(Ordering::SeqCst) {
                    SinkStopReason::Retired(CaptureRetirement::SessionEnded)
                } else {
                    SinkStopReason::ActiveFailure(ActiveStopReason::CaptureFailed)
                };
                self.stop_video(stop_reason)?;
                changed = true;
                continue;
            }
            let restored = self.lock != LockState::Unlocked && lock == LockState::Unlocked;
            let newly_locked = self.lock == LockState::Unlocked && lock != LockState::Unlocked;
            changed |= lock != self.lock
                || windows != self.known_windows
                || monitors != self.known_monitors;
            self.known_monitors = monitors;
            self.lock = lock;
            self.known_windows = windows;
            if lock != LockState::Unlocked {
                self.release_input();
                self.pointer_control.reset();
                self.retry_target = None;
                self.restart = Default::default();
                let cancel = self.files.stop(panespan_core::files::FileReason::Locked);
                self.file_reply(cancel)?;
                self.audio.cancel(&self.shared.audio);
                self.shared.latch_clipboard_off();
                self.clipboard_effects.store(false, Ordering::SeqCst);
                self.image_subscriber = None;
                self.clipboard.set_locked(true);
                self.apps_effects.fetch_add(1, Ordering::SeqCst);
                if newly_locked {
                    self.window_command_effects.fetch_add(1, Ordering::SeqCst);
                }
                if newly_locked || self.thumbnail_job.is_some() || self.catalog_ready {
                    self.retire_thumbnails();
                }
            }
            if restored {
                self.thumbnail_schedule.reset();
            }
            if lock == LockState::Unlocked {
                if self.shared.has_pending_remote_releases() {
                    let _ = self.shared.flush_pending_remote_releases();
                }
                if let Some(target) = self.resume_target.take() {
                    self.start_target(target)?;
                    continue;
                }
            }
            return Ok(changed);
        }
    }

    fn keep_suspended_selection(&self, lock: LockState, windows: &mut Vec<WindowEntry>) {
        let Source::Window(id) = self.active else {
            return;
        };
        if lock != LockState::Unlocked
            || windows.iter().any(|w| w.id == id)
            || !self.shared.platform.window_suspended(id)
        {
            return;
        }
        let Some(index) = self.known_windows.iter().position(|w| w.id == id) else {
            return;
        };
        let entry = self.known_windows[index].clone();

        let at = self.known_windows[..index]
            .iter()
            .filter(|w| windows.iter().any(|now| now.id == w.id))
            .count();
        windows.insert(at.min(windows.len()), entry);
    }

    fn write_list(&mut self) -> io::Result<bool> {
        let withheld =
            self.shared.require_pairing.off && !self.clipboard_effects.load(Ordering::SeqCst);
        let offered = self.lock == LockState::Unlocked && !withheld && self.shared.clipboard_open();
        let clipboard = offered.then_some(if self.shared.image_clipboard_enabled() {
            2
        } else {
            1
        });
        let control = (self.shared.platform.supports_control()
            || self.shared.remote_control_open())
            && !self.shared.unpaired(&self.device);
        let b = window_list_with_capabilities(
            &self.shared.host_name,
            &self.known_windows,
            self.active,
            &self.shared.launch_id,
            self.lock,
            clipboard,
            self.desktop_list().as_ref(),
            WindowCapabilities {
                files: file_capability(self.lock, self.files_paired, self.shared.share_files),
                pencil: (control && self.shared.platform.supports_pen())
                    .then_some(panespan_core::pen::PenInput::GENERATION),
                pinch: (control && self.shared.platform.supports_pinch_and_rotate()).then_some(1),
                key_repeat: control.then_some(2),
                stats: Some(panespan_core::messages::MacStats::GENERATION),
                connection_test: Some(panespan_core::messages::ConnectionTestMessage::GENERATION),
                app_dates: (self.lock == LockState::Unlocked
                    && self.shared.apps_enabled.load(Ordering::SeqCst)
                    && self.shared.platform.apps_available())
                .then_some(panespan_core::messages::AppDates::GENERATION),
                device_takes: Some(panespan_core::messages::DeviceTakes::GENERATION),
                ..Default::default()
            },
        );
        let sent = self.write_to(self.sock, kind::WINDOW_LIST, false, &b)?;
        self.catalog_dirty = !sent;
        if sent {
            self.clipboard_offered = offered;
            if self.away {
                self.catalog_hold.listed(
                    self.known_windows
                        .iter()
                        .map(|w| (w.id, w.bundle_id.as_str())),
                );
            }
        }
        Ok(sent)
    }

    fn send_list(&mut self) -> io::Result<bool> {
        self.refresh_sources("the list")?;
        self.write_list()
    }

    fn black_if_locked(&mut self) -> io::Result<()> {
        if self.lock != LockState::Unlocked {
            let sent =
                self.deliver(
                    self.sock,
                    kind::PARAMETER_SETS,
                    false,
                    BLACK_PARAMETER_SETS,
                    Disclosure::Black,
                )? && self.deliver(self.sock, kind::FRAME, true, BLACK_FRAME, Disclosure::Black)?;
            self.catalog_dirty |= !sent;
        }
        Ok(())
    }

    fn publish_state(&mut self) -> io::Result<()> {
        if self.write_list()? {
            self.write(kind::HOST_SETTINGS, false, &self.settings(None))?;
            self.write_apps()?;
            self.black_if_locked()?;
            self.catalog_ready = self.lock == LockState::Unlocked;
        }
        Ok(())
    }

    fn poll_catalog(&mut self) -> io::Result<()> {
        let changed = self.refresh_sources("poll")?;
        self.restore_fits();
        if changed && (self.capture_failure.is_none() || self.lock != LockState::Unlocked) {
            self.publish_state()?;
        }

        if self.clipboard_offered && self.capture_failure.is_none() && !self.shared.clipboard_open()
        {
            self.write_list()?;
        }
        Ok(())
    }

    fn settings(&self, answering: Option<i64>) -> Vec<u8> {
        let running = self
            .video
            .as_ref()
            .filter(|_| self.lock == LockState::Unlocked && !self.mailbox.is_finished())
            .map(|v| {
                let (width, height) = v.size();
                Running {
                    width,
                    height,
                    fps: self.effective_fps(),
                    mbps: self.encoder_bitrate() / 1_000_000,
                }
            });
        let mut state: serde_json::Value = serde_json::from_slice(&host_settings(
            self.fps,
            u64::from(self.bitrate),
            running,
            answering,
        ))
        .expect("settings decode");
        state["settings"]["captureScale"] = serde_json::json!(self.capture_scale as f64);
        state["frameRates"] = serde_json::json!([30, 60, 120]);
        let quality = Shared::lock(&self.shared.quality);
        if self.files_paired && self.shared.share_files && self.lock == LockState::Unlocked {
            state["sessionPaired"] = serde_json::json!(true);
        }
        state["persistent"] = serde_json::json!(true);
        state["away"] = serde_json::json!({
            "homeBitrate": quality.home.bitrate,
            "homeCaptureScale": quality.home.scale as f64,
            "awayBitrate": quality.away.bitrate,
            "awayCaptureScale": quality.away.scale as f64,
            "thisConnectionAway": self.away,
            "awayRunning": self.away && self.video.is_some() && self.lock == LockState::Unlocked,
        });
        serde_json::to_vec(&state).expect("settings encode")
    }

    fn send_catalog(&mut self) -> io::Result<bool> {
        if !self.send_list()? {
            return Ok(false);
        }
        let s = self.settings(None);
        if !self.write_to(self.sock, kind::HOST_SETTINGS, false, &s)? {
            return Ok(false);
        }
        let info = signed_host_info(
            &self.shared.identity,
            &self.shared.host_name,
            now(),
            !self.shared.addresses.is_empty(),
            self.shared.remote_port,
            &self.shared.addresses,
        )
        .ok_or_else(|| io::Error::other("the host info could not be signed"))?;
        if !self.write_to(self.sock, kind::MAC_INFO, false, &info)? {
            return Ok(false);
        }
        self.write_apps()?;
        self.black_if_locked()?;
        self.catalog_ready = self.lock == LockState::Unlocked;
        self.thumbnail_schedule.reset();
        Ok(true)
    }

    fn catalog_hold_elapsed(&self) -> f64 {
        self.catalog_hold_origin.elapsed().as_secs_f64()
    }

    fn deliver_app_icon(&mut self, payload: &[u8]) -> io::Result<bool> {
        self.deliver(self.sock, kind::APP_ICON, false, payload, Disclosure::Apps)
    }

    fn deliver_thumbnail(&mut self, id: u32, payload: &[u8]) -> io::Result<bool> {
        self.deliver(
            self.sock,
            kind::THUMBNAIL,
            false,
            payload,
            Disclosure::Thumbnail(id),
        )
    }

    fn retire_thumbnails(&mut self) {
        self.catalog_effects.fetch_add(1, Ordering::SeqCst);
        self.thumbnail_job.take();
        self.catalog_ready = false;
        self.thumbnail_schedule.reset();
        self.catalog_hold.drop_all();
    }

    fn catalog_disclosure_blocked(&self, cause: &str) -> bool {
        !self.catalog_ready
            || self.catalog_dirty
            || self.lock != LockState::Unlocked
            || self.shared.lock_state(cause) != LockState::Unlocked
            || self.shared.peer_status(&self.device) != Some(PeerStatus::Paired)
    }

    fn pump_catalog_hold(&mut self) -> io::Result<()> {
        if !self.away || self.catalog_hold.is_empty() {
            return Ok(());
        }
        if self.catalog_disclosure_blocked("the held catalog") {
            self.catalog_hold.drop_all();
            return Ok(());
        }

        if self.connection_test.active {
            return Ok(());
        }
        let now = self.catalog_hold_elapsed();
        let link = panespan_core::pacing::CatalogLink {
            keyframe_busy: self.mailbox.catalog_busy(),
            waiting: 0,

            reached: None,
        };
        let count = self.catalog_hold.ready(link, now);
        for _ in 0..count {
            let Some((item, payload)) = self.catalog_hold.next() else {
                break;
            };
            match item {
                panespan_core::pacing::CatalogItem::Icon(_) => {
                    if !self.deliver_app_icon(&payload)? {
                        self.catalog_hold.drop_all();
                        return Ok(());
                    }
                    self.catalog_hold.went(self.handed_wire_bytes, now);
                }
                panespan_core::pacing::CatalogItem::Thumbnail(id) => {
                    if self.deliver_thumbnail(id, &payload)? {
                        self.catalog_hold.went(self.handed_wire_bytes, now);
                    }
                }
            }
        }
        Ok(())
    }

    fn pump_thumbnails(&mut self) -> io::Result<()> {
        if self.catalog_disclosure_blocked("the thumbnails") {
            if self.thumbnail_job.is_some() {
                self.retire_thumbnails();
            }
            return Ok(());
        }

        if let Some(mut pending) = self.thumbnail_job.take() {
            let still_current = self
                .known_windows
                .iter()
                .any(|window| window == &pending.window)
                && current_catalog(self.shared, "the thumbnails")
                    .1
                    .iter()
                    .any(|window| window == &pending.window);
            if !still_current || !pending.permit.allowed() {
                return Ok(());
            }
            let Some(result) = pending.job.try_result() else {
                self.thumbnail_job = Some(pending);
                return Ok(());
            };
            if let Ok(Some(jpeg)) = result {
                if let Some(payload) = encode_thumbnail(pending.window.id, &jpeg) {
                    if self.away {
                        let now = self.catalog_hold_elapsed();
                        self.catalog_hold.hold(
                            panespan_core::pacing::CatalogItem::Thumbnail(pending.window.id),
                            payload,
                            now,
                        );
                    } else {
                        let _ = self.deliver_thumbnail(pending.window.id, &payload)?;
                    }
                }
            }
            drop(pending);
        }

        if self.thumbnail_job.is_none() {
            let now = Instant::now();
            let Some(id) = self
                .thumbnail_schedule
                .due(&self.known_windows, self.active, now)
                .into_iter()
                .next()
            else {
                return Ok(());
            };
            let Some(window) = self
                .known_windows
                .iter()
                .find(|window| window.id == id)
                .cloned()
            else {
                return Ok(());
            };
            self.thumbnail_schedule.mark_attempt(&window, now);
            let permit = CatalogPermit::new(Arc::clone(&self.catalog_effects));
            if let Ok(job) = self.shared.platform.start_thumbnail(id, permit.clone()) {
                self.thumbnail_job = Some(PendingThumbnail {
                    window,
                    permit,
                    job,
                });
            }
        }
        Ok(())
    }

    fn write_apps(&mut self) -> io::Result<()> {
        if !self.shared.apps_enabled.load(Ordering::SeqCst)
            || self.lock != LockState::Unlocked
            || self.shared.lock_state("the apps") != LockState::Unlocked
            || !self.shared.platform.apps_available()
        {
            return Ok(());
        }
        let apps = self
            .shared
            .platform
            .apps()
            .map_err(|e| io::Error::other(format!("read app catalog: {e}")))?;
        let allowed: std::collections::HashSet<&str> =
            apps.iter().map(|app| app.bundle_id.as_str()).collect();
        let hold_now = self.catalog_hold_elapsed();
        for icon in self.shared.platform.app_icons().unwrap_or_default() {
            if !allowed.contains(icon.bundle_id.as_str()) {
                continue;
            }
            let Some(payload) = encode_app_icon(&icon.bundle_id, &icon.png) else {
                continue;
            };
            if self.away {
                self.catalog_hold.hold(
                    panespan_core::pacing::CatalogItem::Icon(icon.bundle_id),
                    payload,
                    hold_now,
                );
            } else if !self.deliver_app_icon(&payload)? {
                return Ok(());
            }
        }
        let payload = serde_json::to_vec(&apps)
            .map_err(|e| io::Error::other(format!("encode app catalog: {e}")))?;
        let _ = self.deliver(self.sock, kind::APP_LIST, false, &payload, Disclosure::Apps)?;
        Ok(())
    }

    fn check_trust(&mut self) -> io::Result<()> {
        if self.shared.takes_session(&self.device) {
            return Ok(());
        }
        self.files.stop(panespan_core::files::FileReason::NotPaired);
        self.mailbox
            .stop_with(SinkStopReason::Retired(CaptureRetirement::SessionEnded));
        self.clipboard_effects.store(false, Ordering::SeqCst);
        self.apps_effects.fetch_add(1, Ordering::SeqCst);
        self.session_live.store(false, Ordering::SeqCst);
        self.window_command_effects.fetch_add(1, Ordering::SeqCst);
        self.retire_thumbnails();
        self.image_subscriber = None;
        self.clipboard.revoke();
        self.release_input();

        let deadline = Instant::now() + SESSION_WATCH * 2;
        let bytes = wire::message(
            kind::GOODBYE,
            now(),
            false,
            &goodbye("removed", None, Some(false)),
        );
        if matches!(
            send_checked(
                &mut self.conn,
                self.sock,
                &bytes,
                deadline,
                || Instant::now() < deadline
            ),
            Ok(true)
        ) {
            close(&mut self.conn, self.sock);
        }
        let _ = self.sock.shutdown(Shutdown::Both);
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "device no longer paired",
        ))
    }

    fn send_blocking_wait_keepalive(&mut self, last_keepalive: &mut Instant) -> io::Result<bool> {
        if self.lock != LockState::Unlocked || !self.session_live.load(Ordering::SeqCst) {
            return Ok(self.session_live.load(Ordering::SeqCst));
        }
        if last_keepalive.elapsed() < BLOCKING_WAIT_KEEPALIVE {
            return Ok(true);
        }
        let sent = self.write_to(self.sock, kind::TICK, false, &[])?;
        *last_keepalive = Instant::now();
        Ok(sent && self.session_live.load(Ordering::SeqCst))
    }

    fn wait_for_capture<T: Send>(
        &mut self,
        wait: CaptureWait,
        operation: impl FnOnce() -> T + Send,
    ) -> io::Result<(T, bool)> {
        use std::sync::mpsc::{channel, RecvTimeoutError};
        let mut superseded = false;
        let mut last_keepalive = Instant::now();
        std::thread::scope(|scope| {
            let (done, result) = channel();
            scope.spawn(move || {
                let _ = done.send(operation());
            });
            loop {
                match result.recv_timeout(SESSION_WATCH) {
                    Ok(value) => {
                        if wait == CaptureWait::MonitorStart {
                            superseded |= self.watch_monitor_start()?;
                        }
                        return Ok((value, superseded));
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(io::Error::other("capture worker ended"))
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        self.check_trust()?;
                        if wait == CaptureWait::MonitorStart {
                            superseded |= self.watch_monitor_start()?;
                        }
                        let lock = self.shared.lock_state("a capture start");
                        if lock != LockState::Unlocked && (self.lock != lock || self.catalog_dirty)
                        {
                            self.mailbox.stop_with(SinkStopReason::ActiveFailure(
                                ActiveStopReason::Locked(lock),
                            ));
                            self.lock = lock;
                            self.known_windows.clear();
                            self.known_monitors.clear();
                            self.publish_state()?;
                        }
                        if matches!(wait, CaptureWait::MonitorStart | CaptureWait::WindowStart)
                            && !superseded
                        {
                            match self.send_blocking_wait_keepalive(&mut last_keepalive) {
                                Ok(true) => {}
                                Ok(false) => {
                                    self.mailbox.stop_with(SinkStopReason::Retired(
                                        CaptureRetirement::SessionEnded,
                                    ));
                                    self.session_live.store(false, Ordering::SeqCst);
                                    return Err(io::ErrorKind::ConnectionAborted.into());
                                }
                                Err(err) => {
                                    self.mailbox.stop_with(SinkStopReason::Retired(
                                        CaptureRetirement::SessionEnded,
                                    ));
                                    self.session_live.store(false, Ordering::SeqCst);
                                    return Err(err);
                                }
                            }
                        }
                    }
                }
            }
        })
    }

    fn poll_superseding_request(&mut self) -> io::Result<bool> {
        for _ in 0..64 {
            let ready = capture_socket_ready(self.sock)?;
            if self.clipboard_deferred() && self.reader.pending_kind() == Some(kind::CLIPBOARD) {
                return Ok(true);
            }
            if !ready {
                return Ok(false);
            }
            let was_incomplete = self.startup_request_incomplete;
            let before = self.requests.len();
            if !self.receive_requests()? {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let completed = self.requests.len() > before;
            let skip = before + usize::from(was_incomplete && completed);
            let completed_superseding = self
                .requests
                .iter()
                .skip(skip)
                .any(|(h, _, _)| supersedes_in_flight_source(h.kind));
            let incomplete_superseding = self
                .reader
                .pending_kind()
                .is_some_and(supersedes_in_flight_source);
            if completed_superseding {
                return Ok(true);
            }
            if incomplete_superseding && (!was_incomplete || completed) {
                self.startup_request_incomplete = true;
                return Ok(true);
            }
            if self.clipboard_deferred() && self.reader.pending_kind() == Some(kind::CLIPBOARD) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn watch_monitor_start(&mut self) -> io::Result<bool> {
        let result = if self.session_live.load(Ordering::SeqCst) {
            self.poll_superseding_request()
        } else {
            Err(io::ErrorKind::ConnectionAborted.into())
        };
        match result {
            Ok(true) => {
                self.mailbox
                    .stop_with(SinkStopReason::Retired(CaptureRetirement::Stopped));
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(err) => {
                self.mailbox
                    .stop_with(SinkStopReason::Retired(CaptureRetirement::SessionEnded));
                self.session_live.store(false, Ordering::SeqCst);
                Err(err)
            }
        }
    }

    fn wait_for_app_launch<T: Send>(
        &mut self,
        permit: AppPermit,
        operation: impl FnOnce() -> T + Send,
    ) -> io::Result<(T, bool)> {
        use std::sync::mpsc::{channel, RecvTimeoutError};
        let mut superseded = false;
        let watch =
            |session: &mut Self, permit: &AppPermit, superseded: &mut bool| -> io::Result<()> {
                if !session.session_live.load(Ordering::SeqCst) {
                    permit.cancel();
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
                if let Err(err) = session.check_trust() {
                    permit.cancel();
                    return Err(err);
                }
                let lock = session.shared.lock_state("an app launch");
                if lock != LockState::Unlocked {
                    permit.cancel();
                    if session.lock != lock || session.catalog_dirty {
                        session.lock = lock;
                        session.known_windows.clear();
                        session.known_monitors.clear();
                        session.publish_state()?;
                    }
                    return Ok(());
                }
                match session.poll_superseding_request() {
                    Ok(true) => {
                        *superseded = true;
                        permit.cancel();
                        Ok(())
                    }
                    Ok(false) => Ok(()),
                    Err(err) => {
                        permit.cancel();
                        session
                            .mailbox
                            .stop_with(SinkStopReason::Retired(CaptureRetirement::SessionEnded));
                        session.session_live.store(false, Ordering::SeqCst);
                        Err(err)
                    }
                }
            };
        watch(self, &permit, &mut superseded)?;
        let wait_started = Instant::now();
        let mut last_keepalive = Instant::now();
        std::thread::scope(|scope| {
            let (done, response) = channel();
            scope.spawn(move || {
                let _ = done.send(operation());
            });
            loop {
                match response.recv_timeout(SESSION_WATCH) {
                    Ok(value) => {
                        watch(self, &permit, &mut superseded)?;
                        self.mailbox
                            .defer_for_host_wait(wait_started.elapsed(), Instant::now());
                        return Ok((value, superseded));
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        permit.cancel();
                        return Err(io::Error::other("app effect worker ended"));
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        watch(self, &permit, &mut superseded)?;
                        if !superseded {
                            match self.send_blocking_wait_keepalive(&mut last_keepalive) {
                                Ok(true) => {}
                                Ok(false) => {
                                    permit.cancel();
                                    self.mailbox.stop_with(SinkStopReason::Retired(
                                        CaptureRetirement::SessionEnded,
                                    ));
                                    self.session_live.store(false, Ordering::SeqCst);
                                    return Err(io::ErrorKind::ConnectionAborted.into());
                                }
                                Err(err) => {
                                    permit.cancel();
                                    self.mailbox.stop_with(SinkStopReason::Retired(
                                        CaptureRetirement::SessionEnded,
                                    ));
                                    self.session_live.store(false, Ordering::SeqCst);
                                    return Err(err);
                                }
                            }
                        }
                    }
                }
            }
        })
    }

    fn start_target(&mut self, target: CaptureTarget) -> io::Result<()> {
        if self.retry_target.take().is_some() {
            self.restart = Default::default();
        }

        if self.active_target().as_ref() == Some(&target)
            && self.video.is_some()
            && !self.mailbox.is_finished()
        {
            if let Some(v) = &self.video {
                v.request_keyframe();
            }
            return Ok(());
        }
        self.stop_video(SinkStopReason::Retired(CaptureRetirement::ReplacedBy(
            CaptureTargetKind::from_target(&target),
        )))?;
        self.check_trust()?;
        let shared = self.shared;
        let monitor = matches!(target, CaptureTarget::Monitor(_));
        let mut superseded = false;
        if monitor {
            if self.lock != LockState::Unlocked {
                self.diag.record_start_skip(self.lock);
                return Ok(());
            }
            superseded |= self.watch_monitor_start()?;
        }
        let expected = match &target {
            CaptureTarget::Monitor(key) => self
                .known_monitors
                .iter()
                .find(|stop| &stop.key == key)
                .cloned(),
            CaptureTarget::Window(_) => None,
        };
        let live = self.session_live.clone();
        let device = self.device;
        let takes = shared.require_pairing;
        let sink = self.mailbox.clone();
        let fps = self.effective_fps();
        let bitrate = self.encoder_bitrate();
        let scale = self.capture_scale;

        let present = || match &target {
            CaptureTarget::Window(id) => window_eligible(shared, Source::Window(*id)),
            CaptureTarget::Monitor(_) => monitor_eligible(shared, expected.as_ref()),
        };
        let eligible = || live.load(Ordering::SeqCst) && !sink.is_finished() && present();
        if !eligible() {
            if superseded && live.load(Ordering::SeqCst) && self.lock == LockState::Unlocked {
                self.stop_video(SinkStopReason::Retired(CaptureRetirement::Stopped))?;
                return Ok(());
            }
            self.diag.record_start_ineligible(
                "pre-check",
                live.load(Ordering::SeqCst),
                sink.is_finished(),
                present(),
            );
            if live.load(Ordering::SeqCst) && self.lock == LockState::Unlocked {
                self.capture_failure.get_or_insert("targetLost");
            }
            return Ok(());
        }
        let start = || {
            shared
                .platform
                .start_video_scaled(target.clone(), fps, bitrate, scale, sink.clone())
        };
        let wait_kind = if monitor {
            CaptureWait::MonitorStart
        } else {
            CaptureWait::WindowStart
        };
        let (result, wait_superseded) = self.wait_for_capture(wait_kind, || {
            if monitor {
                shared
                    .store
                    .while_admitted(
                        &device,
                        |status| takes.takes(Some(status)),
                        || {
                            if eligible() {
                                start()
                            } else {
                                Err("Desktop target retired".into())
                            }
                        },
                    )
                    .map_err(|err| err.to_string())?
                    .ok_or("Desktop peer no longer paired")?
            } else {
                start()
            }
        })?;
        superseded |= wait_superseded;
        self.check_trust()?;
        match result {
            Ok(v) if eligible() => {
                self.restart.started(Instant::now());
                self.video = Some(v);
                self.active = match target {
                    CaptureTarget::Window(id) => {
                        self.audio.select(&self.shared.audio, Some(id));
                        Source::Window(id)
                    }
                    CaptureTarget::Monitor(key) => {
                        self.selected_monitor = Some(key);
                        Source::Desktop
                    }
                };
                self.catalog_dirty = true;
                if self.away {
                    let now = self.catalog_hold_elapsed();
                    self.catalog_hold.picture_due(now);
                }
                self.fit_to_viewport();
            }
            other => {
                if superseded && live.load(Ordering::SeqCst) && self.lock == LockState::Unlocked {
                    if let Ok(v) = other {
                        self.video = Some(v);
                    }
                    self.stop_video(SinkStopReason::Retired(CaptureRetirement::Stopped))?;
                    return Ok(());
                }
                let timeout =
                    matches!(&other, Err(e) if e == crate::platform::capture_worker::START_TIMEOUT);
                match other {
                    Ok(v) => {
                        self.diag.record_start_ineligible(
                            "post-check",
                            live.load(Ordering::SeqCst),
                            sink.is_finished(),
                            present(),
                        );
                        self.video = Some(v);
                    }
                    Err(e) => {
                        self.diag.stream_error_logged = true;
                        eprintln!("Could not start the stream: {e}");
                    }
                }
                let fail_stop = if !live.load(Ordering::SeqCst) {
                    SinkStopReason::Retired(CaptureRetirement::SessionEnded)
                } else if self.lock != LockState::Unlocked {
                    SinkStopReason::ActiveFailure(ActiveStopReason::Locked(self.lock))
                } else if !present() {
                    SinkStopReason::ActiveFailure(ActiveStopReason::TargetUnavailable)
                } else {
                    SinkStopReason::ActiveFailure(ActiveStopReason::CaptureFailed)
                };
                self.stop_video(fail_stop)?;
                if live.load(Ordering::SeqCst) && self.lock == LockState::Unlocked {
                    if timeout && present() {
                        self.retry_target = Some(target);
                        self.capture_failure = None;
                        self.schedule_retry();
                        return Ok(());
                    }
                    self.capture_failure.get_or_insert(if present() {
                        "captureFailed"
                    } else {
                        "targetLost"
                    });
                }
            }
        }
        Ok(())
    }

    fn detach_video_with(&mut self, reason: SinkStopReason) -> Option<Box<dyn VideoStream>> {
        self.audio.cancel(&self.shared.audio);
        self.release_input();

        self.mailbox.stop_with(reason);
        self.mailbox = Arc::new(Mailbox::new(self.session_live.clone()));
        if !self.away {
            Shared::lock(&self.mailbox.slot).home = Some(Default::default());
        }
        self.parameter_sets = None;
        self.last_keyframe_request = None;
        self.cursor_shape = None;
        self.pointer = None;
        self.pointer_control.reset();
        self.active = Source::None;
        self.catalog_dirty = true;
        self.video.take()
    }

    fn stop_video(&mut self, reason: SinkStopReason) -> io::Result<()> {
        if let Some(video) = self.detach_video_with(reason) {
            let _ = self.wait_for_capture(CaptureWait::Stop, move || drop(video))?;
        }
        Ok(())
    }

    fn finish_capture_failure(&mut self) -> bool {
        let Some(reason) = self.capture_failure.take() else {
            return false;
        };
        self.diag.record_goodbye(reason);
        self.resume_target = None;
        let stop_reason = if reason == "targetLost" {
            ActiveStopReason::TargetUnavailable
        } else {
            ActiveStopReason::CaptureFailed
        };
        let _ = self.stop_video(SinkStopReason::ActiveFailure(stop_reason));
        self.restore_fits();

        let message = match (reason, self.shared.desktop_enabled) {
            ("restartRequired", _) => {
                "Screen capture stopped responding. Restart Sill-win to stream again."
            }
            ("targetLost", false) => {
                "The selected window is no longer available. No other window was selected."
            }
            ("targetLost", true) => {
                "The selected window or display is no longer available. Nothing else was selected."
            }
            (_, false) => "The selected window could not be streamed. Tap this PC to try again.",
            (_, true) => {
                "The selected window or display could not be streamed. Tap this PC to try again."
            }
        };
        self.goodbye(reason, Some(message), Some(false));
        true
    }

    fn goodbye(&mut self, reason: &str, message: Option<&str>, reconnect: Option<bool>) {
        self.audio.cancel(&self.shared.audio);
        let b = goodbye(reason, message, reconnect);
        if matches!(self.write_to(self.sock, kind::GOODBYE, false, &b), Ok(true)) {
            close(&mut self.conn, self.sock);
        }
        let _ = self.sock.shutdown(Shutdown::Both);
    }

    fn remote_owner(&self) -> usize {
        self.remote_guard.owner
    }

    fn release_input(&mut self) {
        self.repeat.stop();
        self.shared.platform.cancel_pen(&self.session_live);
        let release = self.gate.release_all();
        if self.shared.has_remote_held() {
            let _ = self.shared.retire_session_remote_held(self.remote_owner());
            return;
        }
        if let Source::Window(id) = self.active {
            if !release.is_empty() {
                self.shared.platform.inject_bound(id, &release);
            }
        }
    }

    fn leave(&mut self) {
        self.release_input();
        self.fits.close();
    }

    fn refused(&mut self, why: panespan_core::input::Refusal) {
        if self
            .refused_logged
            .is_none_or(|t| t.elapsed() > Duration::from_secs(2))
        {
            println!("Input refused: {why:?}");
            self.refused_logged = Some(Instant::now());
        }
    }

    fn handle(&mut self, header: wire::Header, payload: &[u8]) -> io::Result<()> {
        let arrived = self.shared.lock_state("a request");
        self.handle_arrived(header, payload, arrived)
    }

    fn handle_viewport(&mut self, payload: &[u8]) -> io::Result<()> {
        let (Some(viewport), Some(fps)) = (Viewport::parse(payload), viewport_fps(payload)) else {
            return Ok(());
        };
        let previous = self.viewport.replace(viewport);

        if viewport.ends_fit(previous) && self.fits.restore(None) {
            self.poll_catalog()?;
        }

        if !self.shared.platform.supports_stream_settings() {
            return Ok(());
        }

        self.refresh_sources("a viewport")?;
        if self.lock != LockState::Unlocked {
            return Ok(());
        }

        if fps == self.client_fps {
            return self.apply_viewport_fit();
        }
        let old = self.client_fps;
        let previous_rate = self.effective_fps();
        self.client_fps = fps;
        if self.effective_fps() != previous_rate {
            if let Some(target) = self.active_target() {
                self.stop_video(SinkStopReason::Retired(CaptureRetirement::Stopped))?;
                self.start_target(target)?;
                if self.video.is_none() {
                    self.client_fps = old;
                }
                self.refresh_sources("a viewport")?;
            }
        } else {
            self.apply_viewport_fit()?;
        }
        let state = self.settings(None);
        self.write(kind::HOST_SETTINGS, false, &state)
    }

    fn apply_viewport_fit(&mut self) -> io::Result<()> {
        if self.fit_to_viewport() {
            self.poll_catalog()?;
        }
        Ok(())
    }

    fn fit_to_viewport(&mut self) -> bool {
        let Some(points) = self.viewport.and_then(Viewport::fit_points) else {
            return false;
        };
        let Source::Window(id) = self.active else {
            return false;
        };
        let shared = self.shared;

        if !shared.platform.supports_stream_settings()
            || self.video.is_none()
            || self.mailbox.is_finished()
            || self.lock != LockState::Unlocked
            || !window_eligible(shared, self.active)
        {
            return false;
        }
        let permit = WindowCommandPermit::new(
            Arc::clone(&self.session_live),
            Arc::clone(&self.window_command_effects),
        );
        let effect = shared.store.while_paired(&self.device, || {
            if !permit.allowed() || shared.lock_state("a window fit") != LockState::Unlocked {
                return Err("window fit denied".into());
            }
            shared.platform.fit_window(id, points, permit.clone())
        });
        let Ok(Some(Ok(FitOutcome::Fitted {
            before,
            after,
            asked,
            points: took,
            dpi,
        }))) = effect
        else {
            return false;
        };
        self.fits.fitted(id, before, after, asked, dpi);
        let changed = (before.width, before.height) != (after.width, after.height);
        if let Some((width, height)) = took.filter(|_| changed) {
            println!(
                "Resized the selected window to {width}x{height} pt (asked {}x{}).",
                points.0, points.1
            );
        }
        changed
    }

    fn restore_fits(&mut self) {
        let keep = match (&self.active, &self.resume_target) {
            (Source::Window(id), _) | (Source::None, Some(CaptureTarget::Window(id))) => Some(*id),
            _ => None,
        };
        self.fits.restore(keep);
    }

    fn handle_change_settings(&mut self, payload: &[u8]) -> io::Result<()> {
        let Ok(change) = serde_json::from_slice::<serde_json::Value>(payload) else {
            return Ok(());
        };
        if !change.is_object() {
            return Ok(());
        }
        let token = change.get("token").and_then(|v| v.as_i64());
        let desktop_change = ["virtualDesktop", "virtualDesktopApps"]
            .iter()
            .any(|field| change.get(field).and_then(|v| v.as_bool()).is_some());
        if desktop_change {
            let paired = !self.shared.unpaired(&self.device);
            eprintln!("{}", virtual_desktop_refusal(paired));
        }
        let hdr_change = change.get("hdr").and_then(|v| v.as_str());
        if let Some(word) = hdr_change {
            let paired = !self.shared.unpaired(&self.device);
            if let Some(reason) = hdr_refusal(word, paired) {
                eprintln!("{reason}");
            }
        }
        if !self.shared.platform.supports_stream_settings() {
            if desktop_change || hdr_change.is_some() {
                self.refresh_sources(if desktop_change {
                    "virtual desktop settings"
                } else {
                    "color settings"
                })?;
                let state = self.settings(token);
                self.deliver(
                    self.sock,
                    kind::HOST_SETTINGS,
                    false,
                    &state,
                    Disclosure::Settings,
                )?;
            }
            return Ok(());
        }

        let rate = change
            .get("bitrate")
            .and_then(|v| v.as_u64())
            .filter(|r| valid_bitrate(*r))
            .map(|r| r as u32)
            .unwrap_or(self.bitrate);
        let fps = change
            .get("maxFPS")
            .and_then(|v| v.as_u64())
            .filter(|r| matches!(r, 30 | 60 | 120))
            .map(|r| r as u32)
            .unwrap_or(self.fps);
        let scale = change
            .get("captureScale")
            .and_then(|v| v.as_f64())
            .filter(|v| *v == 1.0 || *v == 2.0)
            .map(|v| v as u32)
            .unwrap_or(self.capture_scale);

        self.refresh_sources("a settings request")?;
        if self.lock == LockState::Unlocked
            && (rate, fps, scale) != (self.bitrate, self.fps, self.capture_scale)
        {
            let old = (self.bitrate, self.fps, self.capture_scale);
            let selected = self.active_target();
            self.stop_video(SinkStopReason::Retired(CaptureRetirement::Stopped))?;
            (self.bitrate, self.fps, self.capture_scale) = (rate, fps, scale);
            if let Some(target) = selected.clone() {
                self.start_target(target)?;
                if self.video.is_none() {
                    (self.bitrate, self.fps, self.capture_scale) = old;
                }
                self.refresh_sources("a settings request")?;
            }
            if self.lock != LockState::Unlocked {
                self.resume_target = None;
                self.stop_video(SinkStopReason::ActiveFailure(ActiveStopReason::Locked(
                    self.lock,
                )))?;
                (self.bitrate, self.fps, self.capture_scale) = old;
            }
            if self.lock == LockState::Unlocked
                && (self.bitrate, self.fps, self.capture_scale) != old
            {
                let mut stored = Shared::lock(&self.shared.quality);
                let mut next = stored.clone();
                next.max_fps = self.fps;
                next.set_route(
                    self.away,
                    panespan_core::quality_policy::Quality {
                        bitrate: self.bitrate,
                        scale: self.capture_scale,
                    },
                );
                if self.shared.store.save_quality(&next).is_ok() {
                    *stored = next;
                } else {
                    drop(stored);
                    self.stop_video(SinkStopReason::Retired(CaptureRetirement::Stopped))?;
                    (self.bitrate, self.fps, self.capture_scale) = old;
                    if let Some(target) = selected {
                        self.start_target(target)?;
                    }
                }
            }
            self.publish_state()?;
        }
        let s = self.settings(token);
        self.write(kind::HOST_SETTINGS, false, &s)
    }

    fn handle_client_stats(&mut self, payload: &[u8]) {
        let Some(stats) = ClientStats::parse(payload) else {
            return;
        };
        if let Some(note) = stats.note.as_deref() {
            if !self.shared.unpaired(&self.device) {
                println!("Device note {}: {note}", stats.device);
            }
        }
        if let Some(line) = self
            .recording
            .report(stats.recording == Some(true), Instant::now())
        {
            println!("{}: {line}", stats.device);
        }
        if self.away {
            let now = self.catalog_hold_elapsed();
            self.catalog_hold.reported(stats.rtt_ms, now);
        }
        if self
            .last_client_stats
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        println!(
            "Client stats {}: {} fps, frame age {} ms, RTT {} ms",
            stats.device, stats.fps, stats.frame_age_ms, stats.rtt_ms
        );
        self.client_stats = Some(stats);
        self.last_client_stats = Some(Instant::now());
    }

    fn tick_due(&self, last_tick: Instant) -> bool {
        !self.catalog_dirty
            && self.video.is_some()
            && !self.mailbox.is_finished()
            && last_tick.elapsed() >= Duration::from_millis(100)
    }

    fn handle_arrived(
        &mut self,
        header: wire::Header,
        payload: &[u8],
        arrived: LockState,
    ) -> io::Result<()> {
        let handled = self.handle_request(header, payload, arrived);
        self.restore_fits();
        handled
    }

    fn file_reply(&mut self, reply: Option<panespan_core::files::FileTransfer>) -> io::Result<()> {
        if let Some(r) = reply {
            let allows_locked = r.op == "cancel" || (r.op == "answer" && r.accept == Some(false));
            if let Some(bytes) = r.encode() {
                self.deliver(
                    self.sock,
                    kind::FILE_TRANSFER,
                    false,
                    &bytes,
                    Disclosure::File { allows_locked },
                )?;
            }
        }
        Ok(())
    }
    fn handle_files(&mut self, k: u8, p: &[u8], arrived: LockState) -> io::Result<()> {
        use panespan_core::files::{FileReason, FileTransfer};
        let shared = self.shared;
        let locked = || {
            arrived != LockState::Unlocked
                || self.lock != LockState::Unlocked
                || shared.lock_state("a file transfer") != LockState::Unlocked
        };
        let mut transfer = (k == kind::FILE_TRANSFER)
            .then(|| FileTransfer::decode(p))
            .flatten();
        let mut receive = |paired: bool| {
            let locked = locked();
            let cancel = if !paired {
                self.files.stop(FileReason::NotPaired)
            } else if locked {
                self.files.stop(FileReason::Locked)
            } else {
                None
            };
            let reply = if k == kind::FILE_CHUNK {
                self.files.chunk(p)
            } else {
                transfer.take().and_then(|t| {
                    self.files.control(
                        t,
                        shared.files_dir.as_deref(),
                        shared.share_files,
                        paired,
                        locked,
                        &shared.file_count,
                    )
                })
            };
            (cancel, reply)
        };

        let permitted = if self.files_paired && self.session_live.load(Ordering::SeqCst) {
            shared
                .store
                .while_paired(&self.device, || receive(true))
                .ok()
                .flatten()
        } else {
            None
        };
        let (cancel, reply) = permitted.unwrap_or_else(|| receive(false));
        self.file_reply(cancel)?;
        self.file_reply(reply)
    }
    fn handle_request(
        &mut self,
        header: wire::Header,
        payload: &[u8],
        arrived: LockState,
    ) -> io::Result<()> {
        match header.kind {
            kind::FILE_CHUNK | kind::FILE_TRANSFER => {
                self.handle_files(header.kind, payload, arrived)?
            }
            kind::SELECT_SOURCE => {
                let Some(source) = Source::parse(payload) else {
                    return Ok(());
                };
                self.diag.select_requests = self.diag.select_requests.saturating_add(1);
                if source == Source::Desktop && arrived != LockState::Unlocked {
                    self.diag.last_select = Some("desktop(locked)");
                    return Ok(());
                }
                self.refresh_sources("a selection")?;
                self.retry_target = None;
                self.restart = Default::default();
                match source {
                    Source::Desktop if self.lock == LockState::Unlocked => {
                        if let Some(stop) =
                            selected_monitor(&self.known_monitors, self.selected_monitor.as_deref())
                        {
                            self.diag.last_select = Some("desktop");
                            self.start_target(CaptureTarget::Monitor(stop.key.clone()))?;
                        } else {
                            self.diag.last_select = Some("desktop(no monitor)");
                        }
                    }
                    Source::Window(id)
                        if self.lock == LockState::Unlocked
                            && self.known_windows.iter().any(|w| w.id == id) =>
                    {
                        self.diag.last_select = Some("window");
                        if let Some(bundle_id) = self
                            .known_windows
                            .iter()
                            .find(|w| w.id == id)
                            .map(|w| w.bundle_id.clone())
                        {
                            Shared::lock(&self.shared.app_use).note(&bundle_id, now());
                        }
                        self.start_target(CaptureTarget::Window(id))?;
                    }
                    Source::None => {
                        self.diag.last_select = Some("none");
                        self.resume_target = None;
                        self.stop_video(SinkStopReason::Retired(CaptureRetirement::Stopped))?;
                    }
                    Source::Window(id)
                        if self.active == Source::None
                            && self.lock == LockState::Unlocked
                            && arrived == LockState::Unlocked =>
                    {
                        self.diag.last_select = Some("window(stale)");
                        self.diag.record_failure_detail(
                            "select_source: requested window not in catalog",
                        );
                        eprintln!("Window pick refused: window #{id} is not in catalog");

                        self.capture_failure = Some("targetLost");
                    }

                    other => {
                        self.diag.last_select = Some("unstreamable");
                        if let Source::Window(id) = other {
                            if self.lock != LockState::Unlocked || arrived != LockState::Unlocked {
                                eprintln!(
                                    "Window pick refused: host locked (window #{id}, lock={:?})",
                                    self.lock
                                );
                            } else {
                                eprintln!("Window pick refused: window #{id} is not in catalog");
                            }
                        }
                    }
                }
                self.refresh_sources("a selection")?;
                self.publish_state()?;
            }
            kind::NEXT_DISPLAY => self.handle_next_display(payload, arrived)?,
            kind::INPUT if arrived == LockState::Unlocked => self.input(payload),
            kind::INPUT => self.release_input(),
            kind::PEN if arrived == LockState::Unlocked => self.pen_input(payload),
            kind::PEN => self.shared.platform.cancel_pen(&self.session_live),
            kind::CLIPBOARD if arrived == LockState::Unlocked => {
                self.handle_clipboard(header, payload)
            }
            kind::LAUNCH_APP => self.handle_launch_app(payload)?,
            kind::WINDOW_COMMAND => self.handle_window_command(payload, arrived)?,
            kind::HELLO => self.accept_hello(payload),
            kind::PING if payload.len() == 8 => self.write(kind::PONG, false, payload)?,
            kind::VIEWPORT => self.handle_viewport(payload)?,
            kind::CLIENT_STATS => self.handle_client_stats(payload),
            kind::KEYFRAME_REQUEST if payload.is_empty() => {
                if self
                    .last_keyframe_request
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
                {
                    self.last_keyframe_request = Some(Instant::now());
                    if let Some(left) = self.shared.keyframe_ignore.ignores() {
                        let name = &b64url(&self.device)[..10];
                        println!("Test keyframes: ignored a keyframe request from {name} ({left} more to ignore).");
                    } else if let Some(v) = &self.video {
                        v.request_keyframe();
                    } else {
                        self.black_if_locked()?;
                    }
                }
            }
            kind::CHANGE_SETTINGS => self.handle_change_settings(payload)?,
            kind::UNLOCK_TYPING => self.handle_unlock_typing(payload)?,

            kind::CAMERA
            | kind::MICROPHONE
            | kind::BRING_TO_DESKTOP
            | kind::GAMEPAD
            | kind::DICTATED_BREAK
            | kind::TOUCHES
            | kind::TEXT_FOCUS => {}
            kind::MAC_STATS => self.handle_mac_stats(payload)?,
            kind::DEVICE_TAKES => self.handle_device_takes(payload),
            kind::CONNECTION_TEST => self.handle_connection_test(payload)?,
            kind::APP_DATES => self.handle_app_dates(payload, arrived)?,
            _ => {}
        }
        Ok(())
    }

    fn handle_app_dates(&mut self, payload: &[u8], arrived: LockState) -> io::Result<()> {
        if arrived != LockState::Unlocked
            || self.lock != LockState::Unlocked
            || !self.shared.apps_enabled.load(Ordering::SeqCst)
            || !self.shared.platform.apps_available()
            || self.shared.lock_state("app dates") != LockState::Unlocked
        {
            return Ok(());
        }
        let Some(ask) = panespan_core::messages::AppDatesAsk::parse(payload) else {
            return Ok(());
        };
        let answer = if ask.of == panespan_core::messages::AppDatesAsk::USED {
            let mut dates = Shared::lock(&self.shared.app_use).dates().clone();
            if let Source::Window(id) = self.active {
                if let Some(entry) = self.known_windows.iter().find(|w| w.id == id) {
                    if !entry.bundle_id.is_empty() {
                        dates.insert(entry.bundle_id.clone(), now().floor());
                    }
                }
            }
            panespan_core::messages::AppDates {
                of: ask.of,
                dates,
                system: None,
            }
        } else {
            let (dates, system) = self.shared.platform.app_updated_dates();
            panespan_core::messages::AppDates {
                of: ask.of,
                dates,
                system: (!system.is_empty()).then_some(system),
            }
        };
        self.write(kind::APP_DATES, false, &answer.encode())
    }

    fn send_connection_test_answer(
        &mut self,
        answer: &panespan_core::messages::ConnectionTestAnswer,
    ) -> io::Result<()> {
        if let Some(encoded) = panespan_core::messages::ConnectionTestMessage::encode_answer(answer)
        {
            self.write(kind::CONNECTION_TEST, false, &encoded)?;
        }
        Ok(())
    }

    fn handle_connection_test(&mut self, payload: &[u8]) -> io::Result<()> {
        use panespan_core::messages::{
            ConnectionTestAnswer, ConnectionTestMessage, ConnectionTestSide, ConnectionTestStep,
            HOST_VERSION,
        };
        if self.peer_connection_test.unwrap_or_default() < 1 {
            return Ok(());
        }
        let t = now();
        if self.connection_test.expired(t) {
            let expired_test = self.connection_test.test;
            self.connection_test.end();
            self.send_connection_test_answer(&ConnectionTestAnswer::to_step(
                Some(expired_test),
                ConnectionTestStep::End,
            ))?;
        }
        let Some(msg) = ConnectionTestMessage::parse(payload) else {
            return Ok(());
        };
        match msg {
            ConnectionTestMessage::Padding(len) => {
                let wire_bytes = len.saturating_add(wire::HEADER_LEN);
                if !self.connection_test.padding(wire_bytes, t) {
                    let test = self.connection_test.test;
                    self.connection_test.end();
                    self.send_connection_test_answer(&ConnectionTestAnswer::to_step(
                        Some(test),
                        ConnectionTestStep::End,
                    ))?;
                }
            }
            ConnectionTestMessage::Ask(ask) => {
                let Some(test) = ask.test else {
                    return Ok(());
                };
                let Some(step) = ask.step.as_deref().and_then(ConnectionTestStep::parse_str) else {
                    return Ok(());
                };
                match step {
                    ConnectionTestStep::Start => {
                        let away = self.away || ask.away == Some(true);
                        let locked = self.lock != LockState::Unlocked
                            || self.shared.lock_state("connection test") != LockState::Unlocked;
                        let speed_skip = if locked {
                            Some("locked".to_string())
                        } else if self.files.is_busy() {
                            Some("busy".to_string())
                        } else {
                            None
                        };
                        let picture_skip =
                            Some(if locked { "locked" } else { "still" }.to_string());
                        self.connection_test
                            .start(test, away, speed_skip.clone(), t);
                        let answer = ConnectionTestAnswer {
                            mac: Some(ConnectionTestSide {
                                app: Some(HOST_VERSION.to_string()),
                                direct_wireless: Some(false),
                                ..Default::default()
                            }),
                            speed_skip,
                            picture_skip,
                            away: Some(self.away),
                            ..ConnectionTestAnswer::to_step(Some(test), ConnectionTestStep::Start)
                        };
                        self.send_connection_test_answer(&answer)?;
                    }
                    ConnectionTestStep::Down => {
                        if !self
                            .connection_test
                            .takes(ConnectionTestStep::Down, test, t)
                        {
                            return Ok(());
                        }
                        let cap =
                            ConnectionTestMessage::burst_bytes(self.connection_test.away, false);
                        let started = Instant::now();
                        let piece = ConnectionTestMessage::padding_payload(test as u64);
                        let piece_wire = piece.len() + wire::HEADER_LEN;
                        let mut sent = 0usize;
                        while sent.saturating_add(piece_wire) <= cap
                            && started.elapsed().as_secs_f64() < ConnectionTestMessage::BURST_SECS
                        {
                            if self.shared.leaving()
                                || !self.session_live.load(Ordering::SeqCst)
                                || self.lock != LockState::Unlocked
                                || self.shared.lock_state("connection test") != LockState::Unlocked
                            {
                                self.connection_test.end();
                                self.send_connection_test_answer(&ConnectionTestAnswer::to_step(
                                    Some(test),
                                    ConnectionTestStep::End,
                                ))?;
                                return Ok(());
                            }
                            self.write(kind::CONNECTION_TEST, false, &piece)?;
                            sent = sent.saturating_add(piece_wire);
                            self.connection_test.works(now());
                        }
                        self.send_connection_test_answer(&ConnectionTestAnswer::to_step(
                            Some(test),
                            ConnectionTestStep::Down,
                        ))?;
                    }
                    ConnectionTestStep::Up => {
                        if self.connection_test.takes(ConnectionTestStep::Up, test, t) {
                            self.send_connection_test_answer(&ConnectionTestAnswer::to_step(
                                Some(test),
                                ConnectionTestStep::Up,
                            ))?;
                        }
                    }
                    ConnectionTestStep::UpEnd => {
                        if self
                            .connection_test
                            .takes(ConnectionTestStep::UpEnd, test, t)
                        {
                            let answer = ConnectionTestAnswer {
                                mbps: self.connection_test.burst.mbps(),
                                ..ConnectionTestAnswer::to_step(
                                    Some(test),
                                    ConnectionTestStep::UpEnd,
                                )
                            };
                            self.send_connection_test_answer(&answer)?;
                        }
                    }
                    ConnectionTestStep::Picture => {
                        if self
                            .connection_test
                            .takes(ConnectionTestStep::Picture, test, t)
                        {
                            let answer = ConnectionTestAnswer {
                                picture_skip: Some("still".to_string()),
                                ..ConnectionTestAnswer::to_step(
                                    Some(test),
                                    ConnectionTestStep::Picture,
                                )
                            };
                            self.send_connection_test_answer(&answer)?;
                        }
                    }
                    ConnectionTestStep::Result => {
                        if self
                            .connection_test
                            .takes(ConnectionTestStep::Result, test, t)
                        {
                            self.send_connection_test_answer(&ConnectionTestAnswer::to_step(
                                Some(test),
                                ConnectionTestStep::Result,
                            ))?;
                        }
                    }
                    ConnectionTestStep::End => {
                        if self.connection_test.active && self.connection_test.test == test {
                            self.connection_test.end();
                            self.send_connection_test_answer(&ConnectionTestAnswer::to_step(
                                Some(test),
                                ConnectionTestStep::End,
                            ))?;
                        }
                    }
                }
            }
            ConnectionTestMessage::Answer(_) => {}
        }
        Ok(())
    }

    fn pump_connection_test(&mut self) -> io::Result<()> {
        if self.connection_test.expired(now()) {
            let test = self.connection_test.test;
            self.connection_test.end();
            self.send_connection_test_answer(
                &panespan_core::messages::ConnectionTestAnswer::to_step(
                    Some(test),
                    panespan_core::messages::ConnectionTestStep::End,
                ),
            )?;
        }
        Ok(())
    }

    fn handle_device_takes(&mut self, payload: &[u8]) {
        let Some(takes) = panespan_core::messages::DeviceTakes::parse(payload) else {
            return;
        };
        let was_picture = self.device_takes.takes_picture();
        self.device_takes = takes;
        if !takes.takes_sound() {
            self.audio.cancel(&self.shared.audio);
        }
        if !was_picture && takes.takes_picture() {
            self.parameter_sets = None;
            self.mailbox.frame_withheld();
            if self.away {
                let now = self.catalog_hold_elapsed();
                self.catalog_hold.picture_due(now);
            }
            if let Some(v) = &self.video {
                v.request_keyframe();
            }
        }
    }

    fn handle_mac_stats(&mut self, payload: &[u8]) -> io::Result<()> {
        let Some(wants) = panespan_core::messages::StatsAsk::wants(payload) else {
            return Ok(());
        };
        if !wants {
            self.stats_subscribed = false;
            return Ok(());
        }
        if self.peer_stats.unwrap_or_default() < 1 {
            return Ok(());
        }
        if !self.stats_subscribed {
            self.stats_subscribed = true;
            self.stats_sent_baseline = self.diag.frames_sent;
            self.stats_dropped_baseline = self.mailbox.dropped();
            self.pump_mac_stats()?;
        }
        Ok(())
    }

    fn pump_mac_stats(&mut self) -> io::Result<()> {
        if !self.stats_subscribed || self.peer_stats.unwrap_or_default() < 1 {
            return Ok(());
        }
        if self
            .last_mac_stats
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return Ok(());
        }
        let sent_now = self.diag.frames_sent;
        let dropped_now = self.mailbox.dropped();
        let sent_delta = sent_now.saturating_sub(self.stats_sent_baseline);
        let dropped_delta = dropped_now.saturating_sub(self.stats_dropped_baseline);
        let stats = panespan_core::messages::MacStats {
            asked: Some(i64::from(self.client_fps)),
            held_by: (self.fps < self.client_fps).then(|| "limit".to_string()),
            sent: Some(sent_delta.min(i64::MAX as u64) as i64),
            dropped: Some(dropped_delta.min(i64::MAX as u64) as i64),
            ..Default::default()
        };
        if let Some(encoded) = stats.encode() {
            self.write(kind::MAC_STATS, false, &encoded)?;
            self.last_mac_stats = Some(Instant::now());
            self.stats_sent_baseline = sent_now;
            self.stats_dropped_baseline = dropped_now;
        }
        Ok(())
    }

    fn handle_unlock_typing(&mut self, payload: &[u8]) -> io::Result<()> {
        let Some(request) = panespan_core::messages::UnlockRequest::parse(payload) else {
            return Ok(());
        };
        let spacing =
            Duration::from_secs(panespan_core::messages::UnlockRequest::REFUSAL_LINE_SPACING_SECS);
        if self
            .last_unlock_refusal_logged
            .is_none_or(|at| at.elapsed() >= spacing)
        {
            self.last_unlock_refusal_logged = Some(Instant::now());
            println!("Unlock typing refused: off (not supported on Windows).");
        }
        let answer = panespan_core::messages::UnlockAnswer::refused(request.token, "off");
        self.write(kind::UNLOCK_TYPING, false, &answer.encode())
    }

    fn handle_next_display(&mut self, payload: &[u8], arrived: LockState) -> io::Result<()> {
        if !payload.is_empty()
            || self.active != Source::Desktop
            || arrived != LockState::Unlocked
            || self.lock != LockState::Unlocked
            || self.shared.lock_state("a display request") != LockState::Unlocked
            || !self.session_live.load(Ordering::SeqCst)
        {
            return Ok(());
        }
        self.check_trust()?;
        let now = Instant::now();
        self.next_display_arrivals
            .retain(|at| now.duration_since(*at) < Duration::from_secs(1));
        if self.next_display_arrivals.len() >= 4 {
            return Ok(());
        }
        self.next_display_arrivals.push_back(now);
        let changed = self.refresh_sources("a display request")?;
        if self.active != Source::Desktop || self.known_monitors.len() < 2 {
            if changed {
                self.publish_state()?;
            }
            return Ok(());
        }
        let Some(previous) = self.selected_monitor.clone() else {
            return Ok(());
        };
        let Some(index) = self
            .known_monitors
            .iter()
            .position(|stop| stop.key == previous)
        else {
            return Ok(());
        };
        let next = self.known_monitors[(index + 1) % self.known_monitors.len()]
            .key
            .clone();
        self.start_target(CaptureTarget::Monitor(next))?;
        if self.active == Source::None {
            let previous = CaptureTarget::Monitor(previous);
            if self.lock == LockState::Unlocked
                && self.shared.lock_state("a display request") == LockState::Unlocked
            {
                let failure = self.capture_failure.take();
                self.start_target(previous.clone())?;
                if self.active == Source::None {
                    self.capture_failure = self.capture_failure.or(failure);
                }
            }
            if self.active == Source::None
                && (self.lock != LockState::Unlocked
                    || self.shared.lock_state("a display request") != LockState::Unlocked)
            {
                self.resume_target = Some(previous);

                self.capture_failure = None;
            }
        }
        self.refresh_sources("a display request")?;
        self.publish_state()
    }

    fn handle_window_command(&mut self, payload: &[u8], arrived: LockState) -> io::Result<()> {
        if self.active == Source::Desktop {
            return Ok(());
        }
        let Some(request) = WindowCommand::parse(payload) else {
            return Ok(());
        };
        let now = Instant::now();
        while self
            .window_command_arrivals
            .front()
            .is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(1))
        {
            self.window_command_arrivals.pop_front();
        }
        if self.window_command_arrivals.len() >= 4 {
            return Ok(());
        }
        self.window_command_arrivals.push_back(now);
        let Some(command) = supported_window_command(request.action) else {
            return Ok(());
        };
        if arrived != LockState::Unlocked
            || self.lock != LockState::Unlocked
            || self.shared.lock_state("a window command") != LockState::Unlocked
            || self.shared.peer_status(&self.device) != Some(PeerStatus::Paired)
        {
            return Ok(());
        }
        let Some(expected) = self
            .known_windows
            .iter()
            .find(|window| window.id == request.id)
            .cloned()
        else {
            return Ok(());
        };
        let permit = WindowCommandPermit::new(
            Arc::clone(&self.session_live),
            Arc::clone(&self.window_command_effects),
        );
        let effect_permit = permit.clone();
        let shared = self.shared;
        let device = self.device;
        let effect = wait_for_live_window_command(self.sock, permit, move || {
            shared.store.while_paired(&device, || {
                if !effect_permit.allowed() {
                    return Err("window command retired".into());
                }
                let (lock, windows) = current_catalog(shared, "a window command");
                if lock != LockState::Unlocked
                    || !effect_permit.allowed()
                    || !windows.iter().any(|window| window == &expected)
                {
                    return Err("window command target changed".into());
                }
                shared
                    .platform
                    .window_command(request.id, command, effect_permit)
            })
        })?;
        if matches!(effect, Ok(Some(Ok(_)))) {
            self.refresh_sources("a window command")?;
            self.publish_state()?;
        }
        Ok(())
    }

    #[allow(dead_code)]
    fn peer_takes_files(&self) -> bool {
        self.peer_files.unwrap_or_default() >= 1
    }

    fn accept_hello(&mut self, payload: &[u8]) {
        let hello = ClientHello::parse(payload);
        self.peer_files = hello.as_ref().and_then(|h| h.files);
        self.peer_stats = hello.as_ref().and_then(|h| h.stats);
        self.peer_connection_test = hello.as_ref().and_then(|h| h.connection_test);
        self.peer_hdr = hello.as_ref().and_then(|h| h.hdr);
        let _offered = hello.and_then(|h| h.audio).unwrap_or_default();
    }

    fn clipboard_gate(&mut self) -> bool {
        let machine_unlocked = self.shared.lock_state("the clipboard") == LockState::Unlocked;
        if !machine_unlocked {
            self.shared.latch_clipboard_off();
            self.clipboard_effects.store(false, Ordering::SeqCst);
            self.image_subscriber = None;
            self.clipboard.set_locked(true);
        }
        if !self.shared.clipboard_setting_holds() {
            self.shared.latch_clipboard_off();
        }
        let open = self.shared.clipboard_open()
            && self.clipboard_effects.load(Ordering::SeqCst)
            && self.session_live.load(Ordering::SeqCst)
            && self.lock == LockState::Unlocked
            && machine_unlocked
            && self.shared.peer_status(&self.device) == Some(PeerStatus::Paired);
        if !open {
            self.clipboard_effects.store(false, Ordering::SeqCst);
            self.image_subscriber = None;
            self.clipboard.revoke();
            self.session_copy_seen = None;
        }
        open && self.clipboard.opted_in()
    }

    fn handle_clipboard(&mut self, header: wire::Header, payload: &[u8]) {
        if !self.clipboard_gate() {
            self.window_copy_bound = None;
            return;
        }

        let images = self.clipboard_images_allowed();
        let result =
            self.clipboard
                .receive_with_images(header, payload, Instant::now(), images, self.away);
        if result.is_ok() {
            if self.shared.image_clipboard_enabled() && self.clipboard.takes_images() {
                if self.image_subscriber.is_none() {
                    self.session_copy_seen = None;
                    self.image_subscriber = Some(
                        self.shared
                            .image_relay
                            .subscribe(panespan_core::messages::Clipboard::image_cap(self.away)),
                    );
                }
            } else {
                self.image_subscriber = None;
            }
        }
        match result {
            Ok(Received::Subscribed) => {
                self.bind_window_copy();
                self.poll_session_clipboard();
            }
            Ok(Received::Stopped) => {
                self.window_copy_bound = None;
                self.session_copy_seen = None;
            }
            Ok(Received::Written) => match self.shared.clipboard_mode {
                ClipboardMode::Off => {}
                ClipboardMode::Window => self.deliver_window_text(),
                ClipboardMode::Session => self.write_session_clipboard(),
            },
            Err(_) => {}
        }
    }

    fn bridge_window(&self) -> Option<u32> {
        let Source::Window(id) = self.active else {
            return None;
        };
        let platform = self.shared.platform.as_ref();
        (self.shared.clipboard_mode == ClipboardMode::Window
            && platform.window_clipboard_available()
            && window_eligible(self.shared, self.active))
        .then_some(id)
    }

    fn bind_window_copy(&mut self) {
        let Some(id) = self.bridge_window() else {
            self.window_copy_bound = None;
            return;
        };
        if self.window_copy_bound.is_none_or(|(bound, _)| bound != id) {
            let sequence = self.shared.platform.window_copy_sequence();
            self.window_copy_bound = Some((id, sequence));
        }
    }

    fn poll_window_copy(&mut self) {
        if !self.clipboard_gate() || !self.clipboard.subscribed() {
            self.window_copy_bound = None;
            return;
        }
        let Some(id) = self.bridge_window() else {
            self.window_copy_bound = None;
            return;
        };
        let after = match self.window_copy_bound {
            Some((bound, sequence)) if bound == id => sequence,
            _ => return self.bind_window_copy(),
        };
        let Ok(Some(copy)) = self.shared.platform.window_copy(id, after) else {
            return;
        };
        if copy.sequence <= after {
            return;
        }
        self.window_copy_bound = Some((id, copy.sequence));

        if self.bridge_window() == Some(id) && self.clipboard_gate() {
            let _ = self.clipboard.local_copy(&copy.text);
        }
    }

    fn clipboard_permit(&self) -> ClipboardPermit {
        ClipboardPermit::new(
            Arc::clone(&self.shared.clipboard_enabled),
            Arc::clone(&self.clipboard_effects),
        )
    }

    fn poll_session_clipboard(&mut self) {
        if self.shared.clipboard_mode != ClipboardMode::Session
            || !self.clipboard_gate()
            || !self.clipboard.subscribed()
        {
            return;
        }
        let mut permit = self.clipboard_permit();
        permit.previous = self.session_copy_seen.flatten();
        if self.clipboard_images_allowed() {
            permit.image_cap = panespan_core::messages::Clipboard::image_cap(self.away);
        }
        let shared = self.shared;
        let read = shared
            .store
            .while_sharing(&self.device, ClipboardMode::Session, || {
                shared.platform.read_clipboard(permit)
            });
        let Ok(Some(Ok(snapshot))) = read else {
            return;
        };
        let copy = snapshot.as_ref().map(|s| (s.sequence, s.fingerprint));
        let Some(seen) = self.session_copy_seen.replace(copy) else {
            return;
        };
        let Some(snapshot) = snapshot.filter(|s| !s.remote_origin && copy != seen) else {
            return;
        };

        if self.clipboard_gate() {
            if let Some(image) = snapshot.image {
                if self.clipboard_images_allowed() {
                    let _ = self.clipboard.local_image(&image, self.away);
                }
            } else {
                let _ = self.clipboard.local_copy(&snapshot.text);
            }
        }
    }

    fn write_session_clipboard(&mut self) {
        if !self.clipboard_gate() {
            return;
        }
        let permit = self.clipboard_permit();
        let shared = self.shared;
        let written = shared
            .store
            .while_sharing(&self.device, ClipboardMode::Session, || {
                if !permit.allowed() || shared.lock_state("the clipboard") != LockState::Unlocked {
                    return Err("clipboard effect denied".to_string());
                }
                if let Some(image) = self.clipboard.owned_image() {
                    if !shared.image_clipboard_enabled() {
                        return Err("clipboard images disabled".into());
                    }
                    shared.platform.write_clipboard_image(image, permit.clone())
                } else {
                    let text = self.clipboard.owned_text().ok_or("empty clipboard")?;
                    shared.platform.write_clipboard(&text, permit.clone())
                }
            });
        if let Ok(Some(Ok(snapshot))) = written {
            self.session_copy_seen = Some(Some((snapshot.sequence, snapshot.fingerprint)));
            if let Some(image) = snapshot.image {
                if self.clipboard_gate() {
                    self.shared
                        .image_relay
                        .forward(image, self.image_subscriber.as_ref());
                }
            }
        }
    }

    fn deliver_window_text(&mut self) {
        let Some(id) = self.bridge_window() else {
            return;
        };
        let Some(text) = self.clipboard.owned_text() else {
            return;
        };
        if !self.clipboard_gate() {
            return;
        }
        let permit = self.clipboard_permit();
        let shared = self.shared;
        let window = ClipboardMode::Window;
        let _ = shared.store.while_sharing(&self.device, window, || {
            if !permit.allowed() || shared.lock_state("the clipboard") != LockState::Unlocked {
                return Err("window text effect denied".to_string());
            }
            shared
                .platform
                .deliver_window_text(id, &text, permit.clone())
        });
    }

    #[allow(dead_code)]
    fn clipboard_local_copy(&mut self, text: &str) -> bool {
        self.clipboard_gate() && self.clipboard.local_copy(text).is_ok()
    }

    fn handle_launch_app(&mut self, payload: &[u8]) -> io::Result<()> {
        let Some(request) = LaunchApp::parse(payload) else {
            eprintln!("App launch refused: malformed request");
            return Ok(());
        };
        if !self.shared.apps_enabled.load(Ordering::SeqCst)
            || !self.shared.platform.apps_available()
        {
            eprintln!("App launch refused: apps disabled");
            return Ok(());
        }
        if self.lock != LockState::Unlocked
            || self.shared.lock_state("an app launch") != LockState::Unlocked
        {
            eprintln!("App launch refused: host locked");
            return Ok(());
        }
        if self.shared.peer_status(&self.device) != Some(PeerStatus::Paired) {
            eprintln!("App launch refused: device not paired");
            return Ok(());
        }
        let permit = AppPermit::new(
            Arc::clone(&self.shared.apps_enabled),
            Arc::clone(&self.apps_effects),
        );
        let shared = self.shared;
        let device = self.device;
        let effect_permit = permit.clone();
        let bundle_id = request.bundle_id.clone();
        let (effect, superseded) = match self.wait_for_app_launch(permit.clone(), move || {
            shared.store.while_paired(&device, || {
                if !effect_permit.allowed()
                    || shared.lock_state("an app launch") != LockState::Unlocked
                {
                    return Err("app launch denied".into());
                }
                shared
                    .platform
                    .launch_app(&request.bundle_id, effect_permit.clone())
            })
        }) {
            Ok(outcome) => outcome,
            Err(err) => {
                eprintln!("App launch aborted before completion: {err}");
                return Err(err);
            }
        };
        let source_id = match effect {
            Ok(Some(Ok(source_id))) => {
                Shared::lock(&self.shared.app_use).note(&bundle_id, now());
                source_id
            }
            Ok(Some(Err(err))) => {
                permit.cancel();
                if superseded {
                    eprintln!("App launch superseded before completion");
                } else {
                    let clean: String = err
                        .chars()
                        .map(|c| if matches!(c, '\r' | '\n') { ' ' } else { c })
                        .collect();
                    eprintln!("App launch failed: {clean}");
                }
                return Ok(());
            }
            Ok(None) => {
                permit.cancel();
                eprintln!("App launch refused: device no longer paired");
                return Ok(());
            }
            Err(err) => {
                permit.cancel();
                eprintln!("App launch failed: trust store error: {err}");
                return Ok(());
            }
        };
        if !permit.allowed() || self.shared.lock_state("an app launch") != LockState::Unlocked {
            permit.cancel();
            if !superseded {
                eprintln!("App launch cancelled before capture start");
            }
            return Ok(());
        }
        self.refresh_sources("an app launch")?;
        if self
            .known_windows
            .iter()
            .any(|window| window.id == source_id)
        {
            self.start_target(CaptureTarget::Window(source_id))?;
            self.refresh_sources("an app launch")?;
            self.publish_state()?;
        } else {
            eprintln!("App launch failed: window #{source_id} not in catalog");
            if self.active == Source::None
                && self.lock == LockState::Unlocked
                && self.session_live.load(Ordering::SeqCst)
            {
                self.diag
                    .record_failure_detail("launch_app: launched window not in catalog");
                self.capture_failure = Some("targetLost");
            }
        }
        Ok(())
    }

    fn pump_clipboard(&mut self) -> io::Result<()> {
        if !self.clipboard_gate() {
            return Ok(());
        }
        if self.clipboard_images_allowed() {
            let pending = self
                .image_subscriber
                .as_ref()
                .and_then(|s| Shared::lock(&s.pending).take());
            if let Some(image) = pending {
                let _ = self.clipboard.local_image(&image, self.away);
            }
        }
        while !self.clipboard.next_is_image() || self.mailbox.clipboard_ready() {
            let Some(delivery) = self.clipboard.take_delivery() else {
                break;
            };
            if delivery.is_image() && !self.clipboard_images_allowed() {
                continue;
            }
            if !self.clipboard.deliverable(&delivery) {
                break;
            }
            let _ = self.deliver(
                self.sock,
                kind::CLIPBOARD,
                false,
                delivery.payload(),
                Disclosure::Clipboard {
                    image: delivery.is_image(),
                },
            )?;
        }
        Ok(())
    }

    fn pen_input(&self, payload: &[u8]) {
        use panespan_core::pen::PenInput;
        let platform = &self.shared.platform;
        let Source::Window(id) = self.active else {
            platform.cancel_pen(&self.session_live);
            return;
        };
        if !platform.supports_control()
            || !platform.supports_pen()
            || self.lock != LockState::Unlocked
            || !self.session_live.load(Ordering::SeqCst)
            || self.shared.unpaired(&self.device)
            || !window_eligible(self.shared, self.active)
        {
            platform.cancel_pen(&self.session_live);
            return;
        }
        let Some(pen) = serde_json::from_slice::<PenInput>(payload)
            .ok()
            .and_then(PenInput::checked)
        else {
            platform.cancel_pen(&self.session_live);
            return;
        };
        let Some(facts) = self.shared.facts(id) else {
            platform.cancel_pen(&self.session_live);
            return;
        };
        if pen_on_target(&pen, &facts, platform.hit_test(id).as_ref())
            && platform.send_pen(&self.session_live, id, &pen)
        {
            return;
        }
        platform.cancel_pen(&self.session_live);
    }
    fn repeat_key(&mut self, now: Instant) {
        if let Some(event) = self.repeat.tick(now, self.last_word) {
            self.deliver_input(event, true);
        }
    }
    fn input(&mut self, payload: &[u8]) {
        if let Some(event) = parse_event(payload) {
            self.deliver_input(event, false);
        } else {
            self.release_input();
        }
    }
    fn deliver_input(&mut self, event: panespan_core::input::Event, repeating: bool) {
        if self.shared.has_pending_remote_releases() && !self.shared.flush_pending_remote_releases()
        {
            return;
        }
        if self.shared.remote_control_open() {
            self.deliver_remote_input(event, repeating);
            return;
        }
        if self.shared.has_remote_held() {
            self.release_input();
            if self.shared.has_pending_remote_releases() {
                return;
            }
        }

        if !self.shared.platform.supports_control() {
            return;
        }
        if !self.session_live.load(Ordering::SeqCst) || self.shared.unpaired(&self.device) {
            self.release_input();
            return;
        }
        let Source::Window(id) = self.active else {
            return;
        };
        let platform = self.shared.platform.clone();
        if self.lock != LockState::Unlocked || !window_eligible(self.shared, self.active) {
            self.release_input();
            return;
        }

        let Some(facts) = self.shared.facts(id) else {
            self.release_input();
            return;
        };
        let hit = platform.hit_test(id);

        let mut next_gate = self.gate.clone();
        match next_gate.decide(&event, &facts, hit.as_ref()) {
            Ok(actions) => {
                if !actions.is_empty() && !platform.inject_bound(id, &actions) {
                    self.release_input();
                    return;
                }
                if !repeating {
                    self.repeat.posted(&event, Instant::now());
                }
            }
            Err((why, release)) => {
                self.repeat.stop();
                platform.cancel_pen(&self.session_live);
                if !release.is_empty() {
                    platform.inject_bound(id, &release);
                }
                self.refused(why);
            }
        }
        self.gate = next_gate;
    }

    fn deliver_remote_input(&mut self, event: panespan_core::input::Event, repeating: bool) {
        use crate::platform::remote_input::PointerControl;
        if self.shared.has_pending_remote_releases() && !self.shared.flush_pending_remote_releases()
        {
            return;
        }
        let shared = self.shared;
        let session_live = &self.session_live;
        let device = &self.device;
        let auth = |release_only: bool| -> bool {
            if release_only {
                return true;
            }
            shared.remote_control_open()
                && session_live.load(Ordering::SeqCst)
                && shared.peer_status(device) == Some(PeerStatus::Paired)
                && !shared.leaving()
                && shared.lock_state("remote control") == LockState::Unlocked
        };
        if self.lock != LockState::Unlocked || !auth(false) {
            self.release_input();
            return;
        }
        let platform = self.shared.platform.clone();
        let now = Instant::now();
        let moves = PointerControl::moves_pointer(&event);
        match self.active {
            Source::Desktop => {
                let expected = self
                    .known_monitors
                    .iter()
                    .find(|stop| Some(&stop.key) == self.selected_monitor.as_ref());
                if !monitor_eligible(self.shared, expected) {
                    self.release_input();
                    return;
                }
                let Some(key) = expected.map(|stop| stop.key.clone()) else {
                    self.release_input();
                    return;
                };
                let Some(bounds) = platform.monitor_bounds(&key) else {
                    self.release_input();
                    return;
                };
                let target = CaptureTarget::Monitor(key);
                let mut next_gate = self.gate.clone();
                match next_gate.decide_desktop(&event, true, bounds) {
                    Ok(actions) => {
                        self.pointer_control.input_arrived(moves, now);
                        if !actions.is_empty() {
                            if moves {
                                self.pointer_control.sill_moved(now);
                            }
                            if !self.shared.inject_remote_tracked(
                                self.remote_owner(),
                                &target,
                                &actions,
                                &auth,
                            ) {
                                self.release_input();
                                return;
                            }
                        }
                        if !repeating {
                            self.repeat.posted(&event, now);
                        }
                        self.gate = next_gate;
                    }
                    Err((why, _release)) => {
                        self.release_input();
                        self.refused(why);
                    }
                }
            }
            Source::Window(id) => {
                if !window_eligible(self.shared, self.active) {
                    self.release_input();
                    return;
                }
                let Some(mut facts) = self.shared.facts(id) else {
                    self.release_input();
                    return;
                };
                if !facts.foreground {
                    let _ = platform.focus_window_for_remote(id);
                    let Some(refreshed) = self.shared.facts(id) else {
                        self.release_input();
                        return;
                    };
                    facts = refreshed;
                }
                let target = CaptureTarget::Window(id);
                let hit = platform.hit_test(id);
                let mut next_gate = self.gate.clone();
                match next_gate.decide_remote_window(&event, &facts, hit.as_ref()) {
                    Ok(actions) => {
                        self.pointer_control.input_arrived(moves, now);
                        if !actions.is_empty() {
                            if moves {
                                self.pointer_control.sill_moved(now);
                            }
                            if !self.shared.inject_remote_tracked(
                                self.remote_owner(),
                                &target,
                                &actions,
                                &auth,
                            ) {
                                self.release_input();
                                return;
                            }
                        }
                        if !repeating {
                            self.repeat.posted(&event, now);
                        }
                        self.gate = next_gate;
                    }
                    Err((why, _release)) => {
                        self.release_input();
                        self.refused(why);
                    }
                }
            }
            Source::None => {
                self.release_input();
            }
        }
    }

    fn can_send_frame(&self) -> bool {
        self.device_takes.takes_picture()
            && self.lock == LockState::Unlocked
            && !self.mailbox.is_finished()
            && self.session_live.load(Ordering::SeqCst)
            && source_eligible(
                self.shared,
                self.active,
                self.known_monitors
                    .iter()
                    .find(|stop| Some(&stop.key) == self.selected_monitor.as_ref()),
            )
    }

    fn cursor_eligible(&self, target: &CaptureTarget) -> bool {
        self.catalog_ready
            && !self.catalog_dirty
            && self.lock == LockState::Unlocked
            && self.session_live.load(Ordering::SeqCst)
            && self.video.is_some()
            && !self.mailbox.is_finished()
            && self.active_target().as_ref() == Some(target)
            && source_eligible(
                self.shared,
                self.active,
                self.known_monitors
                    .iter()
                    .find(|stop| Some(&stop.key) == self.selected_monitor.as_ref()),
            )
    }

    fn pump_cursor_shape(&mut self) -> io::Result<()> {
        let Some(target) = self
            .active_target()
            .filter(|target| self.cursor_eligible(target))
        else {
            self.cursor_shape = None;
            return Ok(());
        };
        let shape = match self.shared.platform.cursor_shape(&target) {
            Ok(shape) => shape,
            Err(error) => {
                eprintln!("Could not read cursor shape: {error}");
                return Ok(());
            }
        };
        if !self.cursor_eligible(&target) {
            self.cursor_shape = None;
            return Ok(());
        }
        let Some(shape) = shape else {
            return Ok(());
        };
        if self.cursor_shape.as_ref() == Some(&shape) {
            return Ok(());
        }
        let sent = write_cursor(&shape, |kind, payload| match kind {
            kind::CURSOR_KIND => self.write_to(self.sock, kind::CURSOR_KIND, false, payload),
            kind::CURSOR_SHAPE => self.write_to(self.sock, kind::CURSOR_SHAPE, false, payload),
            _ => unreachable!("unexpected cursor message kind {kind}"),
        })?;
        self.cursor_shape = sent.then_some(shape);
        Ok(())
    }

    fn log_pointer_error(&mut self, error: &str) {
        if self
            .pointer_error_logged
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
        {
            eprintln!("Could not read pointer position: {error}");
            self.pointer_error_logged = Some(Instant::now());
        }
    }

    fn pump_pointer(&mut self) -> io::Result<()> {
        let Some(target) = self
            .active_target()
            .filter(|target| self.cursor_eligible(target))
        else {
            self.pointer = None;
            return Ok(());
        };
        let sample = match self.shared.platform.pointer_sample(&target) {
            Ok(sample) => sample,
            Err(error) => {
                self.pointer = None;
                self.log_pointer_error(&error);
                return Ok(());
            }
        };
        if !self.cursor_eligible(&target) {
            self.pointer = None;
            return Ok(());
        }
        let Some(sample) = sample else {
            self.pointer = None;
            return Ok(());
        };
        if self.shared.remote_control_open() {
            self.pointer_control
                .read((sample.screen_x, sample.screen_y), Instant::now());
            if !self.pointer_control.host_owns() {
                self.pointer = None;
                return Ok(());
            }
        }
        let Some(pointer) = MacPointer::from_screen(
            sample.screen_x,
            sample.screen_y,
            sample.frame,
            self.inputs_read,
        ) else {
            self.pointer = None;
            self.log_pointer_error("platform returned an invalid frame");
            return Ok(());
        };
        if self.pointer.as_ref() == Some(&pointer) {
            return Ok(());
        }
        let payload = serde_json::to_vec(&pointer).map_err(io::Error::other)?;
        match self.write_to(self.sock, kind::MAC_POINTER, false, &payload) {
            Ok(true) => self.pointer = Some(pointer),
            Ok(false) => self.pointer = None,
            Err(error) => {
                self.pointer = None;
                return Err(error);
            }
        }
        Ok(())
    }

    fn schedule_retry(&mut self) {
        if let Some(delay) = self.restart.stopped(Instant::now()) {
            eprintln!("Capture stopped. Retrying in {delay:?}.");
        } else {
            self.retry_target = None;
            self.diag
                .record_failure_detail("capture restart budget exhausted");
            self.capture_failure = Some("restartRequired");
        }
    }

    fn pump_video(&mut self) -> io::Result<bool> {
        if self.restart.take_due(Instant::now()) {
            if let Some(target) = self.retry_target.take() {
                self.refresh_sources("capture restart")?;
                if self.lock == LockState::Unlocked && self.session_live.load(Ordering::SeqCst) {
                    self.start_target(target.clone())?;
                    if self.capture_failure == Some("captureFailed") {
                        self.capture_failure = None;
                        self.retry_target = Some(target);
                        self.schedule_retry();
                    }
                }
            }
        }

        if self.shared.platform.stop_capture_on_lock()
            && self.shared.lock_state("a frame") != self.lock
        {
            self.poll_catalog()?;
        }
        if self.finish_capture_failure() {
            return Ok(true);
        }

        if self.catalog_dirty {
            return Ok(false);
        }

        if !self.device_takes.takes_picture() {
            let (frame, _) = self.mailbox.take();
            if frame.is_some() {
                self.mailbox.frame_sent(Instant::now())?;
            }
            return Ok(self.finish_capture_failure());
        }
        let (frame, want_key) = self.mailbox.take();
        if want_key {
            if let Some(v) = &self.video {
                v.request_keyframe();
            }
        }
        if let Some(unit) = frame {
            if self.send_frame(&unit)? {
                self.diag.frames_sent = self.diag.frames_sent.saturating_add(1);
                self.mailbox.frame_sent(Instant::now())?;
            } else {
                self.mailbox.frame_withheld();
                self.parameter_sets = None;
                self.poll_catalog()?;
            }
        }
        Ok(self.finish_capture_failure())
    }

    fn send_frame(&mut self, unit: &AccessUnit) -> io::Result<bool> {
        if !self.can_send_frame() {
            return Ok(false);
        }
        if let Some(sets) = unit
            .parameter_sets
            .as_ref()
            .and_then(|s| encode_parameter_sets(s))
        {
            if self.parameter_sets.as_ref() != Some(&sets) || unit.is_keyframe {
                if !self.write_to(self.sock, kind::PARAMETER_SETS, false, &sets)? {
                    return Ok(false);
                }
                self.parameter_sets = Some(sets);

                if !self.can_send_frame() {
                    return Ok(false);
                }
            }
        }
        if self.parameter_sets.is_none() {
            return Ok(false);
        }
        let sent = self.write_to(self.sock, kind::FRAME, unit.is_keyframe, &unit.payload)?;
        if sent && unit.is_keyframe && self.away {
            self.catalog_hold.picture_sent();
        }
        Ok(sent)
    }

    fn clipboard_images_allowed(&mut self) -> bool {
        self.shared.image_clipboard_enabled()
            && self.clipboard.takes_images()
            && self.clipboard_gate()
    }
    fn next_request(&mut self) -> Result<Option<(wire::Header, Vec<u8>)>, wire::TooLarge> {
        let images = self.clipboard_images_allowed();
        self.reader
            .next_with_cap(|kind| wire::max_client_payload(kind, images))
    }
    fn clipboard_deferred(&self) -> bool {
        self.shared.image_clipboard_enabled()
            && self
                .requests
                .iter()
                .any(|(h, _, _)| h.kind == kind::CLIPBOARD)
    }
    fn receive_requests(&mut self) -> io::Result<bool> {
        if self.clipboard_deferred() && self.reader.pending_kind() == Some(kind::CLIPBOARD) {
            return Ok(true);
        }
        if !receive(&mut self.conn, self.sock, &mut self.reader)? {
            return Ok(false);
        }

        let mut arrival = None;
        loop {
            if self.clipboard_deferred() && self.reader.pending_kind() == Some(kind::CLIPBOARD) {
                break;
            }
            let Some((header, payload)) = self
                .next_request()
                .map_err(|e| io::Error::other(format!("a message of {} bytes", e.0)))?
            else {
                break;
            };
            if matches!(header.kind, kind::INPUT | kind::PEN) {
                self.inputs_read = self.inputs_read.saturating_add(1);
            }
            let arrived = *arrival.get_or_insert_with(|| self.shared.lock_state("a request"));
            self.startup_request_incomplete = false;
            let now = Instant::now();
            self.repeat.heard(self.last_word, now);
            self.last_word = now;
            self.requests.push_back((header, payload, arrived));
        }
        Ok(true)
    }

    fn run(&mut self, stop: &AtomicBool) -> io::Result<()> {
        let started = Instant::now();
        let mut greeted = false;
        let mut first_request = None;
        let mut greeting_deadline = None;
        let (mut last_watch, mut last_tick) = (Instant::now(), Instant::now());
        let mut last_cursor = Instant::now() - CURSOR_WATCH;
        let catalog_hold_look = Duration::from_millis(50);
        let mut last_catalog_hold = Instant::now() - catalog_hold_look;
        let mut last_trust = None::<Instant>;
        loop {
            if self.shared.leaving() {
                return Ok(());
            }
            if stop.load(Ordering::SeqCst) {
                self.diag
                    .set_end(crate::platform::capture_diag::SessionEndReason::ReplacedByNewSession);

                self.audio.cancel(&self.shared.audio);
                close(&mut self.conn, self.sock);
                return Ok(());
            }
            if self.mailbox.backlog_expired(started, Instant::now()) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "client video backlog exceeded its limit",
                ));
            }
            if last_trust.is_none_or(|t| t.elapsed() >= SESSION_WATCH) {
                self.check_trust()?;
                let timeout = self.files.tick();
                self.file_reply(timeout)?;
                last_trust = Some(Instant::now());
            }
            if self.device_takes.takes_sound() {
                self.audio.tick(
                    &self.shared.audio,
                    self.shared.platform.clone(),
                    &self.shared.test_lock,
                );
            }
            if greeting_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "catalog did not stabilize during greeting",
                ));
            }

            if !self.receive_requests()? {
                self.diag
                    .set_end(crate::platform::capture_diag::SessionEndReason::PeerClosed);
                return Ok(());
            }
            if !greeted {
                if first_request.is_none() {
                    first_request = self.requests.pop_front();
                }
                if first_request.is_none() && started.elapsed() < HELLO_WAIT {
                    continue;
                }
                if first_request
                    .as_ref()
                    .is_some_and(|(h, _, _)| h.kind == kind::HELLO)
                {
                    let (_, payload, _) = first_request.take().unwrap();
                    self.accept_hello(&payload);
                }
                self.check_trust()?;
                if !self.send_catalog()? {
                    let deadline = *greeting_deadline
                        .get_or_insert_with(|| Instant::now() + GREETING_RETRY_LIMIT);

                    std::thread::sleep(
                        SESSION_WATCH.min(deadline.saturating_duration_since(Instant::now())),
                    );
                    continue;
                }
                greeted = true;
                self.diag.greeted = true;
                greeting_deadline = None;
            }
            loop {
                let next = match first_request.take() {
                    Some(request) => Some(request),
                    None => self.requests.pop_front(),
                };
                let Some((h, p, arrived)) = next else { break };
                self.check_trust()?;
                self.handle_arrived(h, &p, arrived)?;
                if self.finish_capture_failure() {
                    return Ok(());
                }
            }
            self.repeat_key(Instant::now());
            if last_watch.elapsed() >= Duration::from_millis(100) {
                last_watch = Instant::now();
                self.poll_catalog()?;
                if self.finish_capture_failure() {
                    return Ok(());
                }
                self.poll_window_copy();
                self.poll_session_clipboard();
                self.pump_clipboard()?;
                self.pump_mac_stats()?;
                self.pump_connection_test()?;

                if self.shared.has_remote_held()
                    && (!self.shared.remote_control_open()
                        || self.lock != LockState::Unlocked
                        || !source_eligible(
                            self.shared,
                            self.active,
                            self.known_monitors
                                .iter()
                                .find(|stop| Some(&stop.key) == self.selected_monitor.as_ref()),
                        ))
                {
                    self.release_input();
                } else if self.shared.has_pending_remote_releases()
                    && self.lock == LockState::Unlocked
                {
                    let _ = self.shared.flush_pending_remote_releases();
                }
                if self.shared.platform.supports_control() {
                    self.shared.platform.check_pen_focus(&self.session_live);
                    if let Source::Window(id) = self.active {
                        if self
                            .shared
                            .facts(id)
                            .is_none_or(|f| !f.foreground || !f.session_active)
                        {
                            self.release_input();
                        }
                    }
                }
            }
            if self.pump_video()? {
                return Ok(());
            }
            if last_cursor.elapsed() >= CURSOR_WATCH {
                last_cursor = Instant::now();
                self.pump_cursor_shape()?;
                self.pump_pointer()?;
            }
            self.pump_thumbnails()?;
            if last_catalog_hold.elapsed() >= catalog_hold_look {
                last_catalog_hold = Instant::now();
                self.pump_catalog_hold()?;
            }
            if self.tick_due(last_tick) {
                last_tick = Instant::now();
                self.write(kind::TICK, false, &[])?;
            }
        }
    }
}

fn first_message(
    conn: &mut ServerConnection,
    stream: &TcpStream,
    reader: &mut Reader,
    floor: &SillVersion,
) -> Result<(wire::Header, Vec<u8>), Option<ClientHello>> {
    let deadline = Instant::now() + FIRST_MESSAGE_DEADLINE;
    loop {
        let open = receive(conn, stream, reader).unwrap_or(false);
        if let Some(header) = reader.header() {
            if header.kind != kind::HELLO {
                return Err(None);
            }
            match reader.next() {
                Err(_) => return Err(None),
                Ok(Some((header, payload))) => {
                    let hello = ClientHello::parse(&payload);
                    return if hello.as_ref().is_some_and(|h| h.admitted(floor)) {
                        Ok((header, payload))
                    } else {
                        Err(hello)
                    };
                }
                Ok(None) => {}
            }
        }
        if !open || Instant::now() >= deadline {
            return Err(None);
        }
    }
}

fn refuse(
    shared: &Shared,
    conn: ServerConnection,
    stream: &TcpStream,
    peer: SocketAddr,
    hello: Option<&ClientHello>,
    floor: &SillVersion,
) {
    let line = refused_line(hello, &peer.to_string(), floor);
    shared.refusal_log.refused(&line, peer.ip(), floor);
    let slowed = Shared::lock(&shared.gate_refusals).refused(peer.ip(), Instant::now());
    if slowed {
        std::thread::sleep(LOOP_DELAY);
    }
    match &shared.test_goodbye {
        Some(payload) => close_with_goodbye(conn, stream, payload),
        None => {
            let payload = update_goodbye(hello, floor, &shared.host_name);
            close_with_goodbye(conn, stream, &payload);
        }
    }
}

fn close_with_goodbye(mut conn: ServerConnection, stream: &TcpStream, payload: &[u8]) {
    let bytes = wire::message(kind::GOODBYE, now(), false, payload);
    if send(&mut conn, stream, &bytes).is_ok() {
        close(&mut conn, stream);
        let _ = stream.shutdown(Shutdown::Write);
        drain(stream);
    }
    let _ = stream.shutdown(Shutdown::Both);
}

fn drain(mut sock: &TcpStream) {
    let deadline = Instant::now() + CLOSE_WAIT;
    let mut dropped = [0; 16 * 1024];
    while Instant::now() < deadline {
        match sock.read(&mut dropped) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
}

fn session(shared: &Arc<Shared>, mut conn: ServerConnection, stream: TcpStream) -> io::Result<()> {
    let device = peer(&conn).ok_or_else(|| io::Error::other("no client key"))?;

    let trust = shared.store.load_trust().ok();
    let takes = |t: &TrustList| shared.require_pairing.takes(Some(t.status(&device)));
    let Some(trust) = trust.filter(takes) else {
        close(&mut conn, &stream);
        return Ok(());
    };
    stream.set_read_timeout(Some(POLL))?;
    stream.set_write_timeout(Some(SESSION_WATCH))?;
    let mut reader = Reader::new(wire::MAX_CLIENT_PAYLOAD);
    let mut requests = VecDeque::new();

    let floor = floor_at(stream.local_addr().ok().map(|a| a.ip()), &shared.floor);
    if !floor.is_zero() {
        let peer = stream.peer_addr()?;
        let peer = SocketAddr::new(peer.ip().to_canonical(), peer.port());
        match first_message(&mut conn, &stream, &mut reader, &floor) {
            Ok((header, payload)) => {
                requests.push_back((header, payload, shared.lock_state("session start")))
            }
            Err(hello) => {
                refuse(shared, conn, &stream, peer, hello.as_ref(), &floor);
                return Ok(());
            }
        }
        match shared.peer_status(&device) {
            status if shared.require_pairing.takes(status) => {}

            Some(_) => {
                let key = b64url(&device);
                let was = trust.paired.iter().find(|d| d.fingerprint == key);
                let name = was
                    .map(|d| d.name.as_str())
                    .filter(|name| !name.is_empty())
                    .unwrap_or("a device");
                println!("Removed {name}: disconnecting it at {peer}.");
                close_with_goodbye(conn, &stream, &goodbye("removed", None, None));
                return Ok(());
            }

            None => {
                close(&mut conn, &stream);
                return Ok(());
            }
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let shares_clipboard =
        shared.clipboard_enabled.load(Ordering::SeqCst) && !shared.unpaired(&device);
    let clipboard_effects = Arc::new(AtomicBool::new(shares_clipboard));
    let apps_effects = Arc::new(AtomicU64::new(1));
    let session_live = Arc::new(AtomicBool::new(true));
    let window_command_effects = Arc::new(AtomicU64::new(1));
    let catalog_effects = Arc::new(AtomicU64::new(1));
    let id = shared.next_session.fetch_add(1, Ordering::SeqCst);
    {
        let mut active = Shared::lock(&shared.active);
        if let Some(a) = active.as_ref() {
            if a.fingerprint != device {
                drop(active);
                let b = occupied_notice();
                send(
                    &mut conn,
                    &stream,
                    &wire::message(kind::GOODBYE, now(), false, &b),
                )?;

                close(&mut conn, &stream);
                let _ = stream.shutdown(Shutdown::Write);
                drain(&stream);
                let _ = stream.shutdown(Shutdown::Both);
                return Ok(());
            }
            a.stop.store(true, Ordering::SeqCst);
            a.clipboard_effects.store(false, Ordering::SeqCst);
            a.apps_effects.fetch_add(1, Ordering::SeqCst);
            a.session_live.store(false, Ordering::SeqCst);
            a.window_command_effects.fetch_add(1, Ordering::SeqCst);
            a.catalog_effects.fetch_add(1, Ordering::SeqCst);
            shared.audio.revoke();
        }
        let away = stream
            .local_addr()
            .ok()
            .is_some_and(|a| Door::for_bind(a.ip()) == Some(Door::Tailnet));
        let mut privacy = Shared::lock(&shared.privacy);
        if active.is_some() {
            privacy.handoff(away, Instant::now());
        } else {
            privacy.joined(away);
        }
        shared.audio.replace_session(id);
        *active = Some(ActiveSession {
            fingerprint: device,
            stop: stop.clone(),
            clipboard_effects: clipboard_effects.clone(),
            apps_effects: apps_effects.clone(),
            session_live: session_live.clone(),
            window_command_effects: window_command_effects.clone(),
            catalog_effects: catalog_effects.clone(),
            id,
        });
    }

    let owner = loop {
        match shared.capture_owner.try_lock() {
            Ok(owner) => break Some(owner),
            Err(std::sync::TryLockError::Poisoned(e)) => break Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                if stop.load(Ordering::SeqCst) || !shared.takes_session(&device) {
                    break None;
                }
                std::thread::park_timeout(SESSION_WATCH);
            }
        }
    };
    let mut s = Session {
        files: Default::default(),
        peer_files: None,
        peer_stats: None,
        peer_connection_test: None,
        peer_hdr: None,
        stats_subscribed: false,
        last_mac_stats: None,
        stats_sent_baseline: 0,
        stats_dropped_baseline: 0,
        device_takes: panespan_core::messages::DeviceTakes::default(),
        connection_test: panespan_core::messages::ConnectionTestTurn::default(),
        last_unlock_refusal_logged: None,
        files_paired: trust.status(&device) == PeerStatus::Paired,
        audio: crate::server_audio::SessionAudio::new(id),

        shared,
        conn,
        sock: &stream,
        device,
        mailbox: Arc::new(Mailbox::new(session_live.clone())),
        video: None,
        active: Source::None,
        resume_target: None,
        selected_monitor: None,
        known_monitors: vec![],
        next_display_arrivals: VecDeque::new(),
        startup_request_incomplete: false,
        reader,
        requests,
        known_windows: vec![],
        catalog_dirty: false,
        lock: LockState::Unlocked,
        last_word: Instant::now(),
        repeat: Default::default(),
        gate: InputGate::default(),
        parameter_sets: None,
        last_keyframe_request: None,
        cursor_shape: None,
        pointer: None,
        inputs_read: 0,
        pointer_error_logged: None,
        pointer_control: Default::default(),
        remote_guard: RemoteGuard::new(&shared, &session_live),
        viewport: None,
        fits: Fits::new(&shared),
        bitrate: BITRATE,
        fps: FPS,
        client_fps: FPS,
        capture_scale: 1,
        restart: Default::default(),
        retry_target: None,
        capture_failure: None,
        diag: Default::default(),
        away: false,
        recording: RecordingNotice::default(),
        client_stats: None,
        last_client_stats: None,
        refused_logged: None,
        clipboard: ClipboardAdapter::default(),
        clipboard_effects,
        window_copy_bound: None,
        image_subscriber: None,
        session_copy_seen: None,
        clipboard_offered: false,
        apps_effects,
        session_live,
        window_command_effects,
        window_command_arrivals: VecDeque::new(),
        catalog_effects,
        thumbnail_schedule: ThumbnailSchedule::default(),
        thumbnail_job: None,
        catalog_ready: false,
        catalog_hold: panespan_core::pacing::CatalogHold::new(0.0),
        catalog_hold_origin: Instant::now(),
        handed_wire_bytes: 0,
    };
    s.away = stream
        .local_addr()
        .ok()
        .is_some_and(|a| Door::for_bind(a.ip()) == Some(Door::Tailnet));
    s.restore_stream_settings();
    if shared.clipboard_enabled.load(Ordering::SeqCst) && shares_clipboard {
        let _ = s.clipboard.opt_in();
    }

    let result = if owner.is_some() && shared.takes_session(&device) {
        println!("{}", session_line(&device, id, "connected"));
        s.run(&stop)
    } else {
        s.diag.set_end(if owner.is_none() {
            crate::platform::capture_diag::SessionEndReason::ReplacedBeforeStart
        } else {
            crate::platform::capture_diag::SessionEndReason::NotTrustedBeforeStart
        });
        close(&mut s.conn, &stream);
        Ok(())
    };
    s.release_input();
    s.files.stop(panespan_core::files::FileReason::Lost);
    if let Some(line) = s.recording.close() {
        println!("Session {}: {line}", &b64url(&device)[..10]);
    }
    if shared.leaving() {
        s.leave();
        return result;
    }
    s.clipboard_effects.store(false, Ordering::SeqCst);
    s.clipboard.disconnect();
    s.apps_effects.fetch_add(1, Ordering::SeqCst);
    s.session_live.store(false, Ordering::SeqCst);
    s.window_command_effects.fetch_add(1, Ordering::SeqCst);
    s.retire_thumbnails();
    s.audio.cancel(&shared.audio);
    let _ = stream.shutdown(Shutdown::Both);
    drop(s.detach_video_with(SinkStopReason::Retired(CaptureRetirement::SessionEnded)));
    s.fits.restore(None);
    let mut active = Shared::lock(&shared.active);
    if active.as_ref().is_some_and(|a| a.id == id) {
        Shared::lock(&shared.privacy).left(
            result.is_err()
                || !s
                    .conn
                    .process_new_packets()
                    .is_ok_and(|state| state.peer_has_closed()),
            Instant::now(),
        );
        *active = None;
    }
    if result.is_ok() {
        if let Some(line) = s.diag.format_silent_end(&b64url(&device)[..10], id, s.lock) {
            println!("{line}");
        }
    }
    println!("{}", session_line(&device, id, "ended"));
    result
}
