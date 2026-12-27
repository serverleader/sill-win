use panespan_core::origin::Door;
use std::net::{IpAddr, Ipv4Addr};

pub const PORT: u16 = crate::tailscale::PORT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Lan,
    Announce,
    Tailscale,

    Loopback,
    Apps,
    Desktop,
    RemoteControl,
    Keyboard,
    Files,
    Clipboard,
    ClipboardImages,
    LockOnLeave,
    Darken,
    AllowRdp,
}

impl Key {
    pub const ALL: [Key; 14] = [
        Key::Lan,
        Key::Announce,
        Key::Tailscale,
        Key::Loopback,
        Key::Apps,
        Key::Desktop,
        Key::RemoteControl,
        Key::Keyboard,
        Key::Files,
        Key::Clipboard,
        Key::ClipboardImages,
        Key::LockOnLeave,
        Key::Darken,
        Key::AllowRdp,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Key::Lan => "lan",
            Key::Announce => "announce",
            Key::Tailscale => "tailscale",
            Key::Loopback => "loopback",
            Key::Apps => "apps",
            Key::Desktop => "desktop",
            Key::RemoteControl => "remote-control",
            Key::Keyboard => "keyboard",
            Key::Files => "files",
            Key::Clipboard => "clipboard",
            Key::ClipboardImages => "clipboard-images",
            Key::LockOnLeave => "lock-on-leave",
            Key::Darken => "darken",
            Key::AllowRdp => "allow-remote-desktop",
        }
    }

    pub fn default(self) -> bool {
        matches!(self, Key::Lan | Key::Announce | Key::Apps | Key::Files)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    on: [bool; 14],
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            on: Key::ALL.map(Key::default),
        }
    }
}

impl Settings {
    pub fn get(&self, key: Key) -> bool {
        self.on[key as usize]
    }

    pub fn set(&mut self, key: Key, on: bool) {
        self.on[key as usize] = on;
    }

    pub fn available(&self, key: Key) -> bool {
        match key {
            Key::Announce => self.get(Key::Lan),
            Key::ClipboardImages => self.get(Key::Clipboard),
            _ => true,
        }
    }

    pub fn effective(&self, key: Key) -> bool {
        self.get(key) && self.available(key)
    }

    pub fn to_text(&self) -> String {
        Key::ALL
            .iter()
            .map(|k| format!("{}={}\n", k.name(), if self.get(*k) { "on" } else { "off" }))
            .collect()
    }

    pub fn from_text(text: &str) -> Settings {
        let mut settings = Settings::default();
        for line in text.lines() {
            let Some((name, value)) = line.split_once('=') else {
                continue;
            };
            let Some(key) = Key::ALL.iter().find(|k| k.name() == name.trim()) else {
                continue;
            };
            match value.trim() {
                "on" => settings.set(*key, true),
                "off" => settings.set(*key, false),
                _ => settings.set(*key, key.default()),
            }
        }
        settings
    }

    pub fn serve_args(&self, lan: Option<Ipv4Addr>, pair: bool) -> Result<Vec<String>, String> {
        if !self.get(Key::Apps) && !self.get(Key::Desktop) {
            return Err(
                "Choose what to share first: apps and windows, or the whole desktop.".into(),
            );
        }
        if !self.get(Key::Lan) && !self.get(Key::Tailscale) && !self.get(Key::Loopback) {
            return Err(
                "Turn on a network first: Local network, Tailscale or This PC only.".into(),
            );
        }

        if pair && !self.get(Key::Lan) && !self.get(Key::Loopback) {
            return Err(
                "Pairing needs Local network or This PC only on: a new device never pairs over Tailscale."
                    .into(),
            );
        }
        let mut args = vec!["serve".to_string(), "--until-stdin-closes".to_string()];
        if self.get(Key::Lan) {
            let ip = lan.ok_or(
                "This PC has no private network address right now. Connect to your network, or turn off Local network and use Tailscale or This PC only.",
            )?;
            args.extend(["--listen".into(), format!("{ip}:{PORT}")]);
            if self.get(Key::Announce) {
                args.push("--advertise".into());
            }
        }
        if self.get(Key::Loopback) {
            args.extend(["--listen".into(), format!("{}:{PORT}", Ipv4Addr::LOCALHOST)]);
        }
        let flags = [
            (Key::Tailscale, "--tailscale"),
            (Key::Apps, "--apps"),
            (Key::Desktop, "--desktop"),
            (Key::RemoteControl, "--remote-control"),
            (Key::Keyboard, "--keyboard"),
            (Key::LockOnLeave, "--lock-on-disconnect"),
            (Key::Darken, "--privacy-darken"),
            (Key::AllowRdp, "--allow-remote-desktop"),
        ];
        for (key, flag) in flags {
            if self.get(key) {
                args.push(flag.into());
            }
        }
        if !self.get(Key::Files) {
            args.push("--no-share-files".into());
        }
        if self.get(Key::Clipboard) {
            args.extend(["--clipboard".into(), "session".into()]);
            if self.get(Key::ClipboardImages) {
                args.push("--clipboard-images".into());
            }
        }
        if pair {
            args.push("--pair".into());
        }
        Ok(args)
    }
}

pub fn pick_lan(candidates: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    candidates
        .iter()
        .copied()
        .find(|ip| Door::for_bind(IpAddr::V4(*ip)) == Some(Door::Lan))
}

pub fn route_address() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;

    socket.connect("192.0.2.1:9").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    }
}
