use super::qr::QrCode;
use super::settings::{Key, Settings, PORT};
use panespan_core::pairing::PairLink;
use std::net::Ipv4Addr;

pub const PAIRING_SECONDS: u64 = 300;

pub const OFF_CONSOLE_STATUS: &str =
    "This PC is in a Remote Desktop session. Sign in at the PC itself, or turn on Allow over Remote Desktop.";

const COPIED_SECONDS: u64 = 3;

const LOG_LINES: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Sharing,
    Network,
    Devices,
    Privacy,
    About,
}

impl Page {
    pub const ALL: [Page; 6] = [
        Page::Home,
        Page::Sharing,
        Page::Network,
        Page::Devices,
        Page::Privacy,
        Page::About,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Page::Home => "Home",
            Page::Sharing => "Sharing",
            Page::Network => "Network",
            Page::Devices => "Devices",
            Page::Privacy => "Privacy",
            Page::About => "About",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Run {
    Stopped,
    Starting,
    Running,
    Stopping,

    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub fingerprint: String,
    pub name: String,
    pub method: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    Clipboard,
    RemoteControl,
    Remove(Device),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyTarget {
    Server,
    Code,
    Link,
}

impl CopyTarget {
    pub fn name(self) -> &'static str {
        match self {
            CopyTarget::Server => "server",
            CopyTarget::Code => "code",
            CopyTarget::Link => "link",
        }
    }

    pub fn copied_label(self) -> &'static str {
        match self {
            CopyTarget::Server => "Copied server",
            CopyTarget::Code => "Copied code",
            CopyTarget::Link => "Copied link",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyFeedback {
    Copied { target: CopyTarget, until: u64 },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Go(Page),
    Toggle(Key),
    Start,
    Stop,
    Restart,
    Pair,
    CopyServer,
    CopyCode,
    CopyLink,
    CopyResult {
        target: CopyTarget,
        ok: bool,
        reason: Option<String>,
    },
    Remove(String),
    Yes,
    No,
    OpenFiles,
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    SaveSettings,

    SaveRdpSetting(bool),

    SaveClipboard(bool),

    SaveRemoteControl(bool),

    Spawn(Vec<String>),

    StopHost,
    RemoveDevice(String),
    LoadDevices,
    CopyText { target: CopyTarget, text: String },
    OpenFiles,
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub page: Page,
    pub settings: Settings,
    pub run: Run,

    pub stale: bool,
    pub host_id: Option<String>,

    pub doors: Vec<String>,

    sessions: Vec<String>,

    pub live: Option<Settings>,

    live_clipboard_armed: bool,

    live_remote_control_armed: bool,
    pub code: Option<String>,
    pub code_until: u64,

    pub pair_link: Option<String>,

    pub pair_qr: Option<QrCode>,

    pair_link_server: Option<String>,

    pub pair_error: Option<String>,

    pub log_path: Option<String>,

    pub copy_feedback: Option<CopyFeedback>,
    pub devices: Vec<Device>,
    pub revoked: usize,
    pub lan: Option<Ipv4Addr>,

    pub off_console: bool,
    pub notice: Option<String>,
    pub confirm: Option<Confirm>,
    pub log: Vec<String>,

    then: Option<(Vec<String>, Settings)>,
    now: u64,
}

impl State {
    pub fn new(settings: Settings, lan: Option<Ipv4Addr>) -> State {
        State {
            page: Page::Home,
            settings,
            run: Run::Stopped,
            stale: false,
            host_id: None,
            doors: Vec::new(),
            sessions: Vec::new(),
            live: None,
            live_clipboard_armed: false,
            live_remote_control_armed: false,
            code: None,
            code_until: 0,
            pair_link: None,
            pair_qr: None,
            pair_link_server: None,
            pair_error: None,
            log_path: None,
            copy_feedback: None,
            devices: Vec::new(),
            revoked: 0,
            lan,
            off_console: false,
            notice: None,
            confirm: None,
            log: Vec::new(),
            then: None,
            now: 0,
        }
    }

    pub fn active(&self) -> bool {
        !matches!(self.run, Run::Stopped | Run::Failed(_))
    }

    pub fn connected(&self) -> usize {
        self.sessions.len()
    }

    pub fn code_left(&self) -> Option<u64> {
        self.code
            .as_ref()
            .map(|_| self.code_until.saturating_sub(self.now))
    }

    pub fn set_log_path(&mut self, path: String) {
        self.log_path = Some(path);
    }

    pub fn set_off_console(&mut self, off_console: bool) {
        self.off_console = off_console;
    }

    pub fn running_allows_rdp(&self) -> bool {
        self.live
            .as_ref()
            .filter(|_| self.active())
            .unwrap_or(&self.settings)
            .get(Key::AllowRdp)
    }

    pub fn off_console_blocks_sharing(&self) -> bool {
        self.off_console && !self.running_allows_rdp()
    }

    pub fn off_console_blocks_pairing(&self) -> bool {
        self.off_console && !self.settings.get(Key::AllowRdp)
    }

    pub fn pair_server(&self) -> Option<String> {
        if let Some(server) = &self.pair_link_server {
            return Some(server.clone());
        }
        for suffix in [" (Lan)", " (Loopback)"] {
            if let Some(addr) = self.doors.iter().find_map(|d| d.strip_suffix(suffix)) {
                return Some(addr.to_string());
            }
        }
        let s = self
            .live
            .as_ref()
            .filter(|_| self.active())
            .unwrap_or(&self.settings);
        if s.get(Key::Lan) {
            if let Some(ip) = self.lan {
                return Some(format!("{ip}:{PORT}"));
            }
        }
        if s.get(Key::Loopback) {
            return Some(format!("{}:{PORT}", Ipv4Addr::LOCALHOST));
        }
        None
    }

    fn clear_pairing(&mut self) {
        self.code = None;
        self.pair_link = None;
        self.pair_qr = None;
        self.pair_link_server = None;
        self.copy_feedback = None;
    }

    fn set_pair_link(&mut self, url: &str) {
        let Ok(parsed) = PairLink::parse(url) else {
            return;
        };
        let canonical = parsed.to_url();
        self.pair_qr = QrCode::encode(canonical.as_bytes());
        self.pair_link_server = parsed.primary_server();
        self.pair_link = Some(canonical);
    }

    fn start(&mut self, pair: bool) -> Vec<Effect> {
        match self.settings.serve_args(self.lan, pair) {
            Err(why) => {
                self.notice = Some(why);
                vec![]
            }
            Ok(args) => {
                self.notice = None;
                self.stale = false;
                self.clear_pairing();
                if pair {
                    self.pair_error = None;
                }
                if self.active() {
                    self.then = Some((args, self.settings.clone()));
                    self.run = Run::Stopping;
                    vec![Effect::StopHost]
                } else {
                    let settings = self.settings.clone();
                    self.begin(args, settings)
                }
            }
        }
    }

    fn begin(&mut self, args: Vec<String>, settings: Settings) -> Vec<Effect> {
        self.run = Run::Starting;
        self.host_id = None;
        self.doors.clear();
        self.sessions.clear();
        self.live_clipboard_armed = settings.get(Key::Clipboard);
        self.live_remote_control_armed = settings.get(Key::RemoteControl);
        self.live = Some(settings);
        vec![Effect::Spawn(args)]
    }

    fn stop(&mut self) -> Vec<Effect> {
        self.then = None;
        self.clear_pairing();
        self.pair_error = None;
        self.stale = false;
        if self.active() {
            self.run = Run::Stopping;
            vec![Effect::StopHost]
        } else {
            self.run = Run::Stopped;
            vec![]
        }
    }

    pub fn remote_control_saved(&mut self, on: bool) {
        if let Some(live) = &mut self.live {
            live.set(Key::RemoteControl, on && self.live_remote_control_armed);
        }
    }

    pub fn remote_control_save_failed(&mut self, on: bool, why: &str) -> Vec<Effect> {
        self.settings.set(Key::RemoteControl, false);
        self.page = Page::Home;
        self.confirm = None;
        if on {
            self.notice = Some(format!("Remote control was not turned on: {why}"));
            return vec![];
        }
        if self.active() {
            let effects = self.stop();
            self.notice = Some(format!(
                "Sharing is being stopped: remote control could not be turned off ({why})."
            ));
            effects
        } else {
            self.then = None;
            self.clear_pairing();
            self.stale = false;
            self.notice = Some(format!(
                "The remote control setting could not be saved: {why}"
            ));
            vec![]
        }
    }

    pub fn clipboard_saved(&mut self, on: bool) {
        if let Some(live) = &mut self.live {
            live.set(Key::Clipboard, on && self.live_clipboard_armed);
        }
    }

    pub fn clipboard_save_failed(&mut self, on: bool, why: &str) -> Vec<Effect> {
        self.settings.set(Key::Clipboard, false);
        self.page = Page::Home;
        self.confirm = None;
        if on {
            self.notice = Some(format!("Clipboard sharing was not turned on: {why}"));
            return vec![];
        }

        if self.active() {
            let effects = self.stop();
            self.notice = Some(format!(
                "Sharing is being stopped: the clipboard could not be turned off ({why})."
            ));
            effects
        } else {
            self.then = None;
            self.clear_pairing();
            self.stale = false;
            self.notice = Some(format!("The clipboard setting could not be saved: {why}"));
            vec![]
        }
    }

    pub fn rdp_save_failed(&mut self, on: bool, why: &str) -> Vec<Effect> {
        self.settings.set(Key::AllowRdp, false);
        self.page = Page::Home;
        self.confirm = None;
        if on {
            let running_with_rdp = self.active() && self.running_allows_rdp();
            let queued_with_rdp = self
                .then
                .as_ref()
                .is_some_and(|(_, next)| next.get(Key::AllowRdp));
            if running_with_rdp {
                let effects = self.stop();
                self.notice = Some(format!(
                    "Sharing is being stopped: Allow over Remote Desktop could not be saved ({why})."
                ));
                return effects;
            }
            if queued_with_rdp {
                self.then = None;
            }
            self.stale = self.active()
                && self
                    .live
                    .as_ref()
                    .is_some_and(|live| live != &self.settings);
            self.notice = Some(format!(
                "Allow over Remote Desktop was not turned on: {why}"
            ));
            return vec![];
        }
        if self.active() {
            let effects = self.stop();
            self.notice = Some(format!(
                "Sharing is being stopped: Allow over Remote Desktop could not be turned off ({why})."
            ));
            effects
        } else {
            self.then = None;
            self.clear_pairing();
            self.stale = false;
            self.notice = Some(format!(
                "Allow over Remote Desktop could not be saved: {why}"
            ));
            vec![]
        }
    }

    pub fn act(&mut self, action: Action) -> Vec<Effect> {
        if let Action::CopyResult { target, ok, reason } = action {
            self.copy_feedback = Some(if ok {
                CopyFeedback::Copied {
                    target,
                    until: self.now + COPIED_SECONDS,
                }
            } else {
                let why = reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("clipboard unavailable");
                CopyFeedback::Failed(format!("Could not copy {}: {why}", target.name()))
            });
            return vec![];
        }

        if let Some(confirm) = self.confirm.clone() {
            return match action {
                Action::Yes => {
                    self.confirm = None;
                    match confirm {
                        Confirm::Clipboard => {
                            self.settings.set(Key::Clipboard, true);
                            self.stale = self.active();
                            vec![Effect::SaveClipboard(true), Effect::SaveSettings]
                        }
                        Confirm::RemoteControl => {
                            self.settings.set(Key::RemoteControl, true);
                            self.stale = self.active();
                            vec![Effect::SaveRemoteControl(true), Effect::SaveSettings]
                        }
                        Confirm::Remove(device) => {
                            vec![
                                Effect::RemoveDevice(device.fingerprint),
                                Effect::LoadDevices,
                            ]
                        }
                    }
                }
                Action::No => {
                    self.confirm = None;
                    vec![]
                }
                Action::Quit => vec![Effect::Quit],

                Action::Stop => {
                    self.confirm = None;
                    self.stop()
                }
                _ => vec![],
            };
        }
        match action {
            Action::Go(page) => {
                self.page = page;
                self.notice = None;
                self.copy_feedback = None;
                if page == Page::Devices {
                    vec![Effect::LoadDevices]
                } else {
                    vec![]
                }
            }
            Action::Toggle(key) => {
                if !self.settings.available(key) {
                    return vec![];
                }
                let on = !self.settings.get(key);
                if key == Key::Clipboard && on {
                    self.confirm = Some(Confirm::Clipboard);
                    return vec![];
                }
                if key == Key::RemoteControl && on {
                    self.confirm = Some(Confirm::RemoteControl);
                    return vec![];
                }
                self.settings.set(key, on);
                self.notice = None;
                self.stale = self.active();
                if key == Key::Clipboard {
                    vec![Effect::SaveClipboard(false), Effect::SaveSettings]
                } else if key == Key::RemoteControl {
                    vec![Effect::SaveRemoteControl(false), Effect::SaveSettings]
                } else if key == Key::AllowRdp {
                    vec![Effect::SaveRdpSetting(on)]
                } else {
                    vec![Effect::SaveSettings]
                }
            }
            Action::Start | Action::Restart => self.start(false),
            Action::Pair => {
                if self.off_console_blocks_pairing() {
                    self.notice = Some(OFF_CONSOLE_STATUS.into());
                    vec![]
                } else {
                    self.start(true)
                }
            }
            Action::Stop => self.stop(),
            Action::CopyServer => match self.pair_server() {
                Some(server) => vec![Effect::CopyText {
                    target: CopyTarget::Server,
                    text: server,
                }],
                None => vec![],
            },
            Action::CopyCode => match self.code.clone() {
                Some(code) => vec![Effect::CopyText {
                    target: CopyTarget::Code,
                    text: code,
                }],
                None => vec![],
            },
            Action::CopyLink => match self.pair_link.clone() {
                Some(link) => vec![Effect::CopyText {
                    target: CopyTarget::Link,
                    text: link,
                }],
                None => vec![],
            },
            Action::CopyResult { .. } => unreachable!("handled before confirm guard"),
            Action::Remove(fingerprint) => {
                self.confirm = self
                    .devices
                    .iter()
                    .find(|d| d.fingerprint == fingerprint)
                    .cloned()
                    .map(Confirm::Remove);
                vec![]
            }
            Action::OpenFiles => vec![Effect::OpenFiles],
            Action::Quit => vec![Effect::Quit],
            Action::Yes | Action::No => vec![],
        }
    }

    pub fn host_line(&mut self, line: &str) {
        let line = line.trim_end();
        if line.is_empty() {
            return;
        }
        if let Some(url) = line.strip_prefix("Pairing link: ") {
            self.set_pair_link(url.trim());
            return;
        }
        if let Some(safe) = super::sanitize_log_line(line) {
            if self.log.len() == LOG_LINES {
                self.log.remove(0);
            }
            self.log.push(safe);
        }
        if let Some(rest) = line.strip_prefix("Host ID ") {
            self.host_id = rest.split_whitespace().next().map(str::to_string);
            if self.run == Run::Starting {
                self.run = Run::Running;
            }
        } else if let Some(rest) = line.strip_prefix("Listening on ") {
            self.doors.push(rest.trim_end_matches('.').to_string());
        } else if let Some((_, code)) = line.split_once("Enter this code in Sill: ") {
            self.code = Some(code.trim().to_string());
            self.code_until = self.now + PAIRING_SECONDS;
            self.pair_error = None;
        } else if line.starts_with("Paired ") {
            self.clear_pairing();
            self.pair_error = None;
        } else if line.starts_with("Pairing refused") {
            self.pair_error = Some(line.to_string());
            if line.contains("pairing closed") || line.contains("window expired") {
                self.clear_pairing();
            }
        } else if let Some(rest) = line
            .strip_prefix("Session: ")
            .and_then(|l| l.strip_suffix(" connected."))
        {
            let key = session_key(rest);
            if !self.sessions.iter().any(|s| s == key) {
                self.sessions.push(key.to_string());
            }
        } else if let Some(rest) = line
            .strip_prefix("Session: ")
            .and_then(|l| l.strip_suffix(" ended."))
        {
            let key = session_key(rest);
            if let Some(at) = self.sessions.iter().position(|s| s == key) {
                self.sessions.remove(at);
            }
        } else if line == crate::server::CLIPBOARD_OFF_LINE {
            self.live_clipboard_armed = false;
            if let Some(live) = &mut self.live {
                live.set(Key::Clipboard, false);
            }
        }
    }

    pub fn host_exited(&mut self, code: Option<i32>) -> Vec<Effect> {
        let asked = self.run == Run::Stopping;
        self.clear_pairing();
        self.sessions.clear();
        self.doors.clear();
        self.live = None;
        self.live_clipboard_armed = false;
        self.live_remote_control_armed = false;
        if asked {
            return match self.then.take() {
                Some((args, settings)) => self.begin(args, settings),
                None => {
                    self.run = Run::Stopped;
                    vec![]
                }
            };
        }
        let said = self
            .log
            .iter()
            .rev()
            .find_map(|l| l.strip_prefix("Sill-win: "))
            .map(|l| l.lines().next().unwrap_or(l).to_string());
        self.run = Run::Failed(said.unwrap_or_else(|| match code {
            Some(code) => format!("The host stopped by itself (exit {code})."),
            None => "The host stopped by itself.".to_string(),
        }));
        self.stale = false;
        vec![]
    }

    pub fn spawn_failed(&mut self, why: String) {
        self.then = None;
        self.live = None;
        self.live_clipboard_armed = false;
        self.live_remote_control_armed = false;
        self.run = Run::Failed(why);
    }

    pub fn tick(&mut self, now: u64) {
        self.now = now;
        if self.code.is_some() && now >= self.code_until {
            self.clear_pairing();
        }
        if matches!(
            self.copy_feedback,
            Some(CopyFeedback::Copied { until, .. }) if now >= until
        ) {
            self.copy_feedback = None;
        }
    }

    pub fn set_devices(&mut self, devices: Vec<Device>, revoked: usize) {
        if self.code.is_some() && devices.iter().any(|d| !self.devices.contains(d)) {
            self.clear_pairing();
            self.pair_error = None;
        }
        self.devices = devices;
        self.revoked = revoked;
    }
}

fn session_key(rest: &str) -> &str {
    rest.split_whitespace()
        .find(|part| {
            part.starts_with('#') && part.len() > 1 && part[1..].bytes().all(|b| b.is_ascii_digit())
        })
        .unwrap_or(rest.trim())
}
