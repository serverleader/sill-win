use super::settings::{Key, Settings, PORT};
use super::state::{Action, Confirm, CopyFeedback, Page, Run, State, OFF_CONSOLE_STATUS};

pub const WIDTH: i32 = 880;
pub const HEIGHT: i32 = 600;
const SIDE: i32 = 208;
const LEFT: i32 = SIDE + 32;
const CONTENT: i32 = WIDTH - LEFT - 32;
const ROW: i32 = 58;
pub const FONT: &str = "Segoe UI Variable Text";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    fn grown(&self, by: i32) -> Rect {
        Rect::new(self.x - by, self.y - by, self.w + 2 * by, self.h + 2 * by)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Paint {
    Fill {
        rect: Rect,
        radius: i32,
        color: u32,
    },
    Stroke {
        rect: Rect,
        radius: i32,
        color: u32,
        width: i32,
    },

    Scrim {
        rect: Rect,
        color: u32,
        alpha: u8,
    },

    Text {
        rect: Rect,
        text: String,
        size: i32,
        bold: bool,
        color: u32,
        align: Align,
        wrap: bool,
    },

    Qr {
        rect: Rect,
        size: u16,
        modules: Vec<bool>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub rect: Rect,
    pub action: Action,

    #[allow(dead_code)]
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scene {
    pub width: i32,
    pub height: i32,
    pub paints: Vec<Paint>,

    pub hits: Vec<Hit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub name: &'static str,
    pub bg: u32,
    pub side: u32,
    pub surface: u32,
    pub raised: u32,
    pub line: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub warn: u32,
    pub danger: u32,
}

pub const DARK: Theme = Theme {
    name: "dark",
    bg: 0x0E1116,
    side: 0x0A0D11,
    surface: 0x161B22,
    raised: 0x1F2630,
    line: 0x2A323D,
    text: 0xE8EDF2,
    muted: 0x9BA7B4,
    accent: 0x3DDC97,
    on_accent: 0x06281A,
    warn: 0xF2B84B,
    danger: 0xFF7B72,
};

pub const LIGHT: Theme = Theme {
    name: "light",
    bg: 0xF5F7F9,
    side: 0xECEFF3,
    surface: 0xFFFFFF,
    raised: 0xE6EAEF,
    line: 0xD5DBE2,
    text: 0x15191E,
    muted: 0x55606C,
    accent: 0x0B7A4B,
    on_accent: 0xFFFFFF,
    warn: 0x8A5A00,
    danger: 0xB3261E,
};

pub fn text_width(text: &str, size: i32, bold: bool) -> i32 {
    let per = if bold { 0.60 } else { 0.56 };
    (text.chars().count() as f32 * size as f32 * per).ceil() as i32
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    Primary,
    Plain,
    Danger,
}

struct Builder<'a> {
    t: &'a Theme,
    scene: Scene,
    hover: Option<usize>,
    focus: Option<usize>,
}

impl Builder<'_> {
    fn fill(&mut self, rect: Rect, radius: i32, color: u32) {
        self.scene.paints.push(Paint::Fill {
            rect,
            radius,
            color,
        });
    }

    fn stroke(&mut self, rect: Rect, radius: i32, color: u32, width: i32) {
        self.scene.paints.push(Paint::Stroke {
            rect,
            radius,
            color,
            width,
        });
    }

    fn label(&mut self, rect: Rect, text: &str, size: i32, bold: bool, color: u32, align: Align) {
        self.scene.paints.push(Paint::Text {
            rect,
            text: text.into(),
            size,
            bold,
            color,
            align,
            wrap: false,
        });
    }

    fn para(&mut self, rect: Rect, text: &str, size: i32, color: u32) {
        self.scene.paints.push(Paint::Text {
            rect,
            text: text.into(),
            size,
            bold: false,
            color,
            align: Align::Left,
            wrap: true,
        });
    }

    fn hit(&mut self, rect: Rect, action: Action, label: &str) -> bool {
        let index = self.scene.hits.len();
        self.scene.hits.push(Hit {
            rect,
            action,
            label: label.into(),
        });
        if self.focus == Some(index) {
            let ring = rect.grown(3);
            self.scene.paints.push(Paint::Stroke {
                rect: ring,
                radius: 8,
                color: self.t.text,
                width: 2,
            });
        }
        self.hover == Some(index)
    }

    fn card(&mut self, rect: Rect) {
        self.fill(rect, 10, self.t.surface);
        self.stroke(rect, 10, self.t.line, 1);
    }

    fn button(&mut self, rect: Rect, text: &str, kind: Button, action: Option<Action>) {
        let enabled = action.is_some();
        let hot = match action {
            Some(action) => self.hit(rect, action, text),
            None => false,
        };
        let t = self.t;
        let (fill, ink, edge) = match (enabled, kind) {
            (false, _) => (t.raised, t.muted, t.line),
            (true, Button::Primary) => (t.accent, t.on_accent, t.accent),
            (true, Button::Plain) => (t.raised, t.text, t.line),
            (true, Button::Danger) => (t.surface, t.danger, t.danger),
        };
        self.fill(rect, 8, fill);
        self.stroke(rect, 8, if hot { t.text } else { edge }, 1);
        self.label(rect, text, 14, true, ink, Align::Center);
    }

    fn toggle(&mut self, rect: Rect, on: bool, enabled: bool) {
        let t = self.t;
        let (track, knob) = match (enabled, on) {
            (false, _) => (t.raised, t.line),
            (true, true) => (t.accent, t.on_accent),
            (true, false) => (t.raised, t.muted),
        };
        self.fill(rect, rect.h / 2, track);
        if !(enabled && on) {
            self.stroke(rect, rect.h / 2, t.line, 1);
        }
        let side = rect.h - 6;
        let x = if on {
            rect.x + rect.w - side - 3
        } else {
            rect.x + 3
        };
        self.fill(Rect::new(x, rect.y + 3, side, side), side / 2, knob);
    }

    fn switch_row(
        &mut self,
        card: Rect,
        index: i32,
        settings: &Settings,
        key: Key,
        title: &str,
        sub: &str,
    ) {
        let y = card.y + index * ROW;
        let row = Rect::new(card.x, y, card.w, ROW);
        let enabled = settings.available(key);
        let on = settings.effective(key);
        let hot = enabled
            && self.hit(
                row.grown(-4),
                Action::Toggle(key),
                &format!("{title}: {}", if on { "on" } else { "off" }),
            );
        if hot {
            self.fill(row.grown(-4), 8, self.t.raised);
        }
        if index > 0 {
            self.fill(Rect::new(card.x + 16, y, card.w - 32, 1), 0, self.t.line);
        }
        let ink = if enabled { self.t.text } else { self.t.muted };
        let text_w = card.w - 16 - 72;
        self.label(
            Rect::new(card.x + 16, y + 9, text_w, 20),
            title,
            14,
            true,
            ink,
            Align::Left,
        );
        self.label(
            Rect::new(card.x + 16, y + 30, text_w, 18),
            sub,
            12,
            false,
            self.t.muted,
            Align::Left,
        );
        self.toggle(Rect::new(card.x + card.w - 56, y + 18, 40, 22), on, enabled);
    }

    fn group(&mut self, y: i32, title: &str, rows: i32) -> Rect {
        self.label(
            Rect::new(LEFT, y, CONTENT, 16),
            title,
            11,
            true,
            self.t.muted,
            Align::Left,
        );
        let card = Rect::new(LEFT, y + 22, CONTENT, rows * ROW);
        self.card(card);
        card
    }

    fn header(&mut self, title: &str, sub: &str) {
        self.label(
            Rect::new(LEFT, 26, CONTENT, 32),
            title,
            24,
            true,
            self.t.text,
            Align::Left,
        );
        self.label(
            Rect::new(LEFT, 60, CONTENT, 20),
            sub,
            13,
            false,
            self.t.muted,
            Align::Left,
        );
    }
}

fn mark(paints: &mut Vec<Paint>, x: i32, y: i32, size: i32, ink: u32, accent: u32, behind: u32) {
    let u = |n: i32| n * size / 32;
    let pane = Rect::new(x + u(2), y + u(4), u(22), u(18));
    paints.push(Paint::Stroke {
        rect: pane,
        radius: u(4),
        color: ink,
        width: u(2).max(1),
    });
    paints.push(Paint::Fill {
        rect: Rect::new(x + u(2), y + u(24), u(22), u(2).max(1)),
        radius: u(1),
        color: ink,
    });
    let tablet = Rect::new(x + u(16), y + u(12), u(14), u(18));
    paints.push(Paint::Fill {
        rect: tablet.grown(u(2).max(1)),
        radius: u(5),
        color: behind,
    });
    paints.push(Paint::Fill {
        rect: tablet,
        radius: u(3),
        color: accent,
    });
}

pub fn icon(size: i32) -> Scene {
    let mut paints = vec![Paint::Fill {
        rect: Rect::new(0, 0, size, size),
        radius: size * 7 / 32,
        color: DARK.surface,
    }];
    let inner = size * 3 / 4;
    let pad = (size - inner) / 2;
    mark(
        &mut paints,
        pad,
        pad,
        inner,
        DARK.text,
        DARK.accent,
        DARK.surface,
    );
    Scene {
        width: size,
        height: size,
        paints,
        hits: Vec::new(),
    }
}

fn status_words(state: &State) -> (&'static str, String) {
    match &state.run {
        Run::Stopped if state.off_console_blocks_sharing() => {
            ("Not sharing", OFF_CONSOLE_STATUS.into())
        }
        Run::Stopped => ("Not sharing", "Nothing on this PC is reachable.".into()),
        Run::Starting => ("Starting", "Opening the doors you chose.".into()),
        Run::Stopping => ("Stopping", "Putting windows back and closing.".into()),
        Run::Failed(why) => ("Sharing stopped", why.clone()),
        Run::Running if state.off_console_blocks_sharing() => {
            ("Sharing paused", OFF_CONSOLE_STATUS.into())
        }
        Run::Running => {
            let devices = match state.connected() {
                0 => "No device connected".to_string(),
                1 => "1 device connected".to_string(),
                n => format!("{n} devices connected"),
            };
            ("Sharing", devices)
        }
    }
}

fn shared_now(settings: &Settings) -> Vec<&'static str> {
    [
        (Key::Apps, "Apps and windows"),
        (Key::Desktop, "Whole desktop"),
        (Key::RemoteControl, "Remote control"),
        (Key::Keyboard, "Keyboard"),
        (Key::Files, "Files"),
        (Key::Clipboard, "Clipboard"),
        (Key::Tailscale, "Tailscale"),
        (Key::AllowRdp, "Remote Desktop"),
    ]
    .into_iter()
    .filter(|(key, _)| settings.effective(*key))
    .map(|(_, name)| name)
    .collect()
}

fn pairing_how(settings: &Settings) -> &'static str {
    match (settings.get(Key::Lan), settings.get(Key::Loopback)) {
        (false, true) => "Shows a code for 5 minutes. With This PC only, anything that reaches 127.0.0.1 here can pair, a tunnel you set up included.",
        (true, true) => "Shows a code for 5 minutes. A device on the same network can pair, and so can anything that reaches 127.0.0.1 here.",
        _ => "Shows a code for 5 minutes. A device pairs once, on the same network as this PC, and reconnects by itself after that.",
    }
}

fn home(b: &mut Builder, state: &State) {
    let t = *b.t;
    b.header(
        "Home",
        "Stream this PC's windows to Sill on your iPhone or iPad.",
    );
    let card = Rect::new(LEFT, 100, CONTENT, 116);
    b.card(card);
    let (title, detail) = status_words(state);
    let dot = match state.run {
        Run::Running if state.off_console_blocks_sharing() => t.warn,
        Run::Running => t.accent,
        Run::Failed(_) => t.danger,
        Run::Stopped if state.off_console_blocks_sharing() => t.warn,
        Run::Stopped => t.muted,
        _ => t.warn,
    };
    b.fill(Rect::new(card.x + 20, card.y + 26, 12, 12), 6, dot);
    b.label(
        Rect::new(card.x + 44, card.y + 18, 380, 28),
        title,
        20,
        true,
        t.text,
        Align::Left,
    );
    let rdp_detail =
        matches!(state.run, Run::Stopped | Run::Running) && state.off_console_blocks_sharing();
    b.para(
        Rect::new(card.x + 44, card.y + 50, 380, 36),
        &detail,
        if rdp_detail { 12 } else { 13 },
        if matches!(state.run, Run::Failed(_)) {
            t.danger
        } else if rdp_detail {
            t.warn
        } else {
            t.muted
        },
    );
    if state.run == Run::Running {
        let mut where_ = state.doors.join(", ");
        if let Some(id) = &state.host_id {
            where_ = if where_.is_empty() {
                format!("Host {id}")
            } else {
                format!("Host {id} at {where_}")
            };
        }
        b.label(
            Rect::new(card.x + 44, card.y + 84, 520, 18),
            &where_,
            12,
            false,
            t.muted,
            Align::Left,
        );
    }
    let button = Rect::new(card.x + card.w - 164, card.y + 20, 144, 40);
    match state.run {
        Run::Stopped | Run::Failed(_) => b.button(
            button,
            "Start sharing",
            Button::Primary,
            Some(Action::Start),
        ),
        Run::Running => b.button(button, "Stop sharing", Button::Plain, Some(Action::Stop)),
        Run::Starting => b.button(button, "Starting", Button::Plain, None),
        Run::Stopping => b.button(button, "Stopping", Button::Plain, None),
    }
    let mut y = card.y + card.h + 12;
    if state.stale {
        let bar = Rect::new(LEFT, y, CONTENT, 52);
        b.fill(bar, 10, t.surface);
        b.stroke(bar, 10, t.warn, 1);
        b.label(
            Rect::new(bar.x + 20, bar.y, 400, bar.h),
            "Settings changed. Restart sharing to use them.",
            13,
            false,
            t.text,
            Align::Left,
        );
        b.button(
            Rect::new(bar.x + bar.w - 124, bar.y + 8, 108, 36),
            "Restart",
            Button::Plain,
            Some(Action::Restart),
        );
        y += 64;
    }
    if let Some(notice) = &state.notice {
        b.para(Rect::new(LEFT + 4, y, CONTENT - 8, 38), notice, 13, t.warn);
        y += 44;
    }
    match (
        &state.code,
        state.code_left(),
        state.off_console_blocks_sharing(),
    ) {
        (Some(code), Some(left), false) => {
            let pair = Rect::new(LEFT, y, CONTENT, 256);
            b.card(pair);
            let qr_box = Rect::new(pair.x + 18, pair.y + 18, 220, 220);
            if let Some(qr) = &state.pair_qr {
                b.scene.paints.push(Paint::Qr {
                    rect: qr_box,
                    size: qr.size as u16,
                    modules: qr.modules().to_vec(),
                });
            } else {
                b.fill(qr_box, 8, t.raised);
                b.stroke(qr_box, 8, t.line, 1);
                b.label(qr_box, "No QR link", 13, false, t.muted, Align::Center);
            }
            let rx = pair.x + 254;
            let rw = pair.w - 270;
            b.label(
                Rect::new(rx, pair.y + 14, rw, 16),
                "PAIRING CODE",
                11,
                true,
                t.muted,
                Align::Left,
            );
            b.label(
                Rect::new(rx, pair.y + 32, rw, 38),
                code,
                26,
                true,
                t.accent,
                Align::Left,
            );
            b.label(
                Rect::new(rx, pair.y + 74, rw, 16),
                "SERVER",
                11,
                true,
                t.muted,
                Align::Left,
            );
            let server_opt = state.pair_server();
            let server_text = server_opt.as_deref().unwrap_or("Unavailable");
            b.label(
                Rect::new(rx, pair.y + 92, rw, 22),
                server_text,
                15,
                true,
                t.text,
                Align::Left,
            );
            b.button(
                Rect::new(rx, pair.y + 122, 112, 34),
                "Copy server",
                Button::Plain,
                server_opt.as_ref().map(|_| Action::CopyServer),
            );
            b.button(
                Rect::new(rx + 122, pair.y + 122, 104, 34),
                "Copy code",
                Button::Plain,
                Some(Action::CopyCode),
            );
            b.button(
                Rect::new(rx + 236, pair.y + 122, 102, 34),
                "Copy link",
                Button::Plain,
                state.pair_link.as_ref().map(|_| Action::CopyLink),
            );
            let closes = format!(
                "Scan the QR or enter the server and code in Sill. Closes in {}:{:02}.",
                left / 60,
                left % 60
            );
            b.para(Rect::new(rx, pair.y + 164, rw, 36), &closes, 12, t.muted);
            match (&state.pair_error, &state.copy_feedback) {
                (None, Some(CopyFeedback::Copied { target, .. })) => {
                    b.label(
                        Rect::new(rx, pair.y + 204, rw, 18),
                        target.copied_label(),
                        12,
                        true,
                        t.accent,
                        Align::Left,
                    );
                }
                (None, Some(CopyFeedback::Failed(err))) => {
                    let shown: String = err.chars().take(92).collect();
                    b.para(Rect::new(rx, pair.y + 202, rw, 44), &shown, 12, t.danger);
                }
                (Some(err), None) => {
                    let shown: String = err.chars().take(92).collect();
                    b.para(Rect::new(rx, pair.y + 202, rw, 44), &shown, 12, t.danger);
                }
                (Some(pair_err), Some(CopyFeedback::Copied { target, .. })) => {
                    b.label(
                        Rect::new(rx, pair.y + 200, rw, 18),
                        target.copied_label(),
                        12,
                        true,
                        t.accent,
                        Align::Left,
                    );
                    let shown: String = pair_err.chars().take(92).collect();
                    b.para(Rect::new(rx, pair.y + 218, rw, 32), &shown, 11, t.danger);
                }
                (Some(pair_err), Some(CopyFeedback::Failed(copy_err))) => {
                    let copy_shown: String = copy_err.chars().take(48).collect();
                    b.para(
                        Rect::new(rx, pair.y + 200, rw, 18),
                        &copy_shown,
                        11,
                        t.danger,
                    );
                    let pair_shown: String = pair_err.chars().take(92).collect();
                    b.para(
                        Rect::new(rx, pair.y + 218, rw, 32),
                        &pair_shown,
                        11,
                        t.danger,
                    );
                }
                (None, None) => {}
            }
            y += pair.h + 12;
        }
        _ => {
            let pair = Rect::new(LEFT, y, CONTENT, 132);
            b.card(pair);
            b.label(
                Rect::new(pair.x + 20, pair.y + 18, 380, 24),
                "Pair a device",
                16,
                true,
                t.text,
                Align::Left,
            );
            let blocked = state.off_console_blocks_pairing();
            let how = if blocked {
                OFF_CONSOLE_STATUS
            } else {
                pairing_how(&state.settings)
            };
            b.para(
                Rect::new(pair.x + 20, pair.y + 48, 360, 60),
                how,
                13,
                if blocked { t.warn } else { t.muted },
            );
            b.button(
                Rect::new(pair.x + pair.w - 164, pair.y + 20, 144, 40),
                "Pair a device",
                Button::Plain,
                (!blocked).then_some(Action::Pair),
            );
            if state.active() && !blocked {
                b.label(
                    Rect::new(pair.x + pair.w - 228, pair.y + 68, 208, 18),
                    "Sharing restarts for a moment.",
                    12,
                    false,
                    t.muted,
                    Align::Right,
                );
            }
            y += pair.h + 12;
            if let Some(err) = &state.pair_error {
                let err_h = if state.log_path.is_some() { 76 } else { 54 };
                if y + err_h <= HEIGHT - 16 {
                    let bar = Rect::new(LEFT, y, CONTENT, err_h);
                    b.fill(bar, 10, t.surface);
                    b.stroke(bar, 10, t.danger, 1);
                    let shown: String = err.chars().take(150).collect();
                    b.para(
                        Rect::new(bar.x + 16, bar.y + 10, bar.w - 32, 36),
                        &shown,
                        12,
                        t.danger,
                    );
                    if let Some(path) = &state.log_path {
                        let log_line: String = format!("Log: {path}").chars().take(84).collect();
                        b.label(
                            Rect::new(bar.x + 16, bar.y + 48, bar.w - 32, 18),
                            &log_line,
                            11,
                            false,
                            t.muted,
                            Align::Left,
                        );
                    }
                    y += err_h + 12;
                }
            }
        }
    }
    if y + 58 <= HEIGHT - 16 {
        b.label(
            Rect::new(LEFT, y, CONTENT, 16),
            if state.active() {
                "SHARED NOW"
            } else {
                "SHARED WHEN ON"
            },
            11,
            true,
            t.muted,
            Align::Left,
        );
        let mut x = LEFT;
        let mut cy = y + 24;
        for name in shared_now(
            state
                .live
                .as_ref()
                .filter(|_| state.active())
                .unwrap_or(&state.settings),
        ) {
            let w = text_width(name, 12, false) + 24;
            if x > LEFT && x + w > LEFT + CONTENT {
                x = LEFT;
                cy += 32;
            }
            if cy + 26 > HEIGHT - 16 {
                break;
            }
            b.fill(Rect::new(x, cy, w, 26), 13, t.raised);
            b.label(
                Rect::new(x, cy, w, 26),
                name,
                12,
                false,
                t.text,
                Align::Center,
            );
            x += w + 8;
        }
    }
}

fn sharing(b: &mut Builder, state: &State) {
    let s = &state.settings;
    if state.off_console_blocks_sharing() {
        b.label(
            Rect::new(LEFT, 20, CONTENT, 32),
            "Sharing",
            24,
            true,
            b.t.text,
            Align::Left,
        );
        b.para(
            Rect::new(LEFT, 54, CONTENT, 34),
            OFF_CONSOLE_STATUS,
            12,
            b.t.warn,
        );
    } else {
        b.header(
            "Sharing",
            "What a paired device can see and do. Changes apply the next time sharing starts.",
        );
    }
    let card = b.group(92, "WHAT TO SHARE", 2);
    b.switch_row(
        card,
        0,
        s,
        Key::Apps,
        "Apps and windows",
        "Pick an app or window in Sill. Only that window, never what is behind it.",
    );
    b.switch_row(
        card,
        1,
        s,
        Key::Desktop,
        "Whole desktop",
        "Everything on this PC's monitors, as you would see it sitting here.",
    );
    let card = b.group(242, "CONTROL", 2);
    b.switch_row(
        card,
        0,
        s,
        Key::RemoteControl,
        "Remote control",
        "Move the mouse, click, scroll and type on this PC, in any app.",
    );
    b.switch_row(
        card,
        1,
        s,
        Key::Keyboard,
        "Keyboard",
        "Type into the window in front. Refused if another window takes over.",
    );
    let card = b.group(392, "TRANSFERS", 3);
    b.switch_row(
        card,
        0,
        s,
        Key::Files,
        "Receive files and photos",
        "Saved to Downloads\\Sill and marked as coming from another device.",
    );
    b.switch_row(
        card,
        1,
        s,
        Key::Clipboard,
        "Clipboard",
        "The whole Windows clipboard, both ways. Reads what you copy in any app.",
    );
    b.switch_row(
        card,
        2,
        s,
        Key::ClipboardImages,
        "Images in the clipboard",
        "Copied pictures too, PNG and JPEG. Needs Clipboard.",
    );
}

fn network(b: &mut Builder, state: &State) {
    let s = &state.settings;
    b.header(
        "Network",
        "Where this PC can be reached while sharing. Nothing listens until you start.",
    );
    let card = b.group(96, "DOORS", 4);
    let address = match state.lan {
        Some(ip) => format!("Devices on your own network. This PC is {ip}, port {PORT}."),
        None => "Devices on your own network. This PC has no private address right now.".into(),
    };
    b.switch_row(card, 0, s, Key::Lan, "Local network", &address);
    b.switch_row(
        card,
        1,
        s,
        Key::Announce,
        "Show in Sill's list",
        "Announces this PC by name so Sill finds it without typing an address.",
    );
    b.switch_row(
        card,
        2,
        s,
        Key::Tailscale,
        "Tailscale",
        "Reconnect from other networks through your tailnet. Pairing stays local.",
    );
    b.switch_row(
        card,
        3,
        s,
        Key::Loopback,
        "This PC only",
        &format!("127.0.0.1, port {PORT}. For a tunnel you set up; works with no network."),
    );
    let note = Rect::new(LEFT, 368, CONTENT, 112);
    b.card(note);
    b.label(
        Rect::new(note.x + 20, note.y + 14, CONTENT - 40, 22),
        "No public ports",
        14,
        true,
        b.t.text,
        Align::Left,
    );
    let words = "Sill-win listens only on the addresses switched on here, and only while sharing. It never opens a port to the internet and changes no router or firewall setting.";
    b.para(
        Rect::new(note.x + 20, note.y + 40, CONTENT - 40, 56),
        words,
        13,
        b.t.muted,
    );
}

fn devices(b: &mut Builder, state: &State) {
    let t = *b.t;
    b.header(
        "Devices",
        "iPhones and iPads that paired with this PC. Remove one to refuse it from now on.",
    );
    const SHOWN: usize = 6;
    if state.devices.is_empty() {
        let card = Rect::new(LEFT, 100, CONTENT, 140);
        b.card(card);
        b.label(
            Rect::new(card.x, card.y + 40, card.w, 26),
            "No devices yet",
            18,
            true,
            t.text,
            Align::Center,
        );
        b.label(
            Rect::new(card.x, card.y + 72, card.w, 20),
            "Pair one from Home, with Sill open on the device.",
            13,
            false,
            t.muted,
            Align::Center,
        );
    } else {
        let rows = state.devices.len().min(SHOWN) as i32;
        let card = Rect::new(LEFT, 100, CONTENT, rows * ROW);
        b.card(card);
        for (i, device) in state.devices.iter().take(SHOWN).enumerate() {
            let y = card.y + i as i32 * ROW;
            if i > 0 {
                b.fill(Rect::new(card.x + 16, y, card.w - 32, 1), 0, t.line);
            }
            let name: String = device.name.chars().take(40).collect();
            b.label(
                Rect::new(card.x + 16, y + 9, 420, 20),
                &name,
                14,
                true,
                t.text,
                Align::Left,
            );
            let key: String = device.fingerprint.chars().take(10).collect();
            b.label(
                Rect::new(card.x + 16, y + 30, 420, 18),
                &format!("Paired by {}. Key {key}", device.method),
                12,
                false,
                t.muted,
                Align::Left,
            );
            b.button(
                Rect::new(card.x + card.w - 112, y + 12, 96, 34),
                "Remove",
                Button::Danger,
                Some(Action::Remove(device.fingerprint.clone())),
            );
        }
    }
    let mut y = 100 + (state.devices.len().clamp(1, SHOWN) as i32) * ROW + 16;
    if state.devices.is_empty() {
        y = 256;
    }
    if state.devices.len() > SHOWN {
        let more = format!(
            "And {} more. `Sill-win devices list` shows them all.",
            state.devices.len() - SHOWN
        );
        b.label(
            Rect::new(LEFT + 4, y, CONTENT, 18),
            &more,
            12,
            false,
            t.muted,
            Align::Left,
        );
        y += 24;
    }
    if state.revoked > 0 {
        let words = if state.revoked == 1 {
            "1 removed device is refused. Sill-win devices restore KEY lets it pair again."
                .to_string()
        } else {
            format!(
                "{} removed devices are refused. Sill-win devices restore KEY lets one pair again.",
                state.revoked
            )
        };
        b.label(
            Rect::new(LEFT + 4, y, CONTENT, 18),
            &words,
            12,
            false,
            t.muted,
            Align::Left,
        );
    }
}

fn privacy(b: &mut Builder, state: &State) {
    let s = &state.settings;
    b.header(
        "Privacy",
        "What happens on this PC while a device is connected, and when it leaves.",
    );
    let card = b.group(96, "WHILE YOU ARE AWAY FROM THIS PC", 2);
    b.switch_row(
        card,
        0,
        s,
        Key::Darken,
        "Darken this PC's screens",
        "People near this PC do not watch what you do from the device.",
    );
    b.switch_row(
        card,
        1,
        s,
        Key::LockOnLeave,
        "Lock when the last device leaves",
        "Locks Windows 30 seconds after the last device disconnects.",
    );
    let rdp = b.group(250, "REMOTE DESKTOP", 1);
    b.switch_row(
        rdp,
        0,
        s,
        Key::AllowRdp,
        "Allow over Remote Desktop",
        "Allow pairing and sharing in an active, unlocked Remote Desktop session.",
    );
    b.label(
        Rect::new(LEFT, 338, CONTENT, 18),
        "Remote control is not available while this PC is in a Remote Desktop session.",
        12,
        false,
        b.t.muted,
        Align::Left,
    );
    b.label(
        Rect::new(LEFT, 356, CONTENT, 18),
        "The Keyboard switch still types into the shared window.",
        12,
        false,
        b.t.muted,
        Align::Left,
    );
    let note = Rect::new(LEFT, 386, CONTENT, 150);
    b.card(note);
    b.label(
        Rect::new(note.x + 20, note.y + 14, CONTENT - 40, 22),
        "Always, whatever is switched on",
        14,
        true,
        b.t.text,
        Align::Left,
    );
    let facts = [
        "Only devices you paired with a code can connect, and each can be removed.",
        "Locking this PC stops the picture, input and the clipboard at once.",
        "Remote control is off by default and asks you before turning on.",
        "The saved identity is protected by your Windows account.",
    ];
    for (i, fact) in facts.iter().enumerate() {
        let y = note.y + 44 + i as i32 * 24;
        b.fill(Rect::new(note.x + 22, y + 7, 6, 6), 3, b.t.accent);
        b.label(
            Rect::new(note.x + 38, y, CONTENT - 60, 20),
            fact,
            13,
            false,
            b.t.muted,
            Align::Left,
        );
    }
}

fn about(b: &mut Builder, _state: &State) {
    let t = *b.t;
    b.header("About", "An independent Windows host for the Sill app.");
    let card = Rect::new(LEFT, 100, CONTENT, 364);
    b.card(card);
    mark(
        &mut b.scene.paints,
        card.x + 20,
        card.y + 20,
        48,
        t.text,
        t.accent,
        t.surface,
    );
    b.label(
        Rect::new(card.x + 84, card.y + 18, 300, 28),
        "Sill-win",
        20,
        true,
        t.text,
        Align::Left,
    );
    b.label(
        Rect::new(card.x + 84, card.y + 46, 500, 20),
        concat!(
            "Version ",
            env!("CARGO_PKG_VERSION"),
            ". Works with the stock Sill app for iPhone and iPad."
        ),
        13,
        false,
        t.muted,
        Align::Left,
    );
    let paragraphs = [
        "Sill-win is open source and independent. It is not an official Sill release and is not affiliated with or endorsed by Sill's author.",
        "Licensed under Apache-2.0. Sill's protocol and its notices are credited in LICENSE and NOTICE.",
        "Closing this window while sharing keeps sharing from the tray icon. Quit from the tray icon's menu.",
        "Everything here is also a command: run Sill-win --help in a terminal.",
    ];
    for (i, words) in paragraphs.iter().enumerate() {
        b.para(
            Rect::new(card.x + 20, card.y + 88 + i as i32 * 60, CONTENT - 40, 52),
            words,
            13,
            if i == 0 { t.text } else { t.muted },
        );
    }

    b.label(
        Rect::new(card.x + 20, card.y + 332, CONTENT - 40, 18),
        "Made by ShadowAgent. shadowagent.ai",
        12,
        false,
        t.muted,
        Align::Left,
    );
}

fn sidebar(b: &mut Builder, state: &State) {
    let t = *b.t;
    b.fill(Rect::new(0, 0, SIDE, HEIGHT), 0, t.side);
    b.fill(Rect::new(SIDE - 1, 0, 1, HEIGHT), 0, t.line);
    mark(&mut b.scene.paints, 20, 22, 32, t.text, t.accent, t.side);
    b.label(
        Rect::new(62, 22, 130, 32),
        "Sill-win",
        17,
        true,
        t.text,
        Align::Left,
    );
    for (i, page) in Page::ALL.into_iter().enumerate() {
        let rect = Rect::new(10, 76 + i as i32 * 44, SIDE - 20, 38);
        let here = state.page == page;
        let hot = b.hit(rect, Action::Go(page), page.title());
        if here || hot {
            b.fill(rect, 8, if here { t.raised } else { t.surface });
        }
        if hot {
            b.stroke(rect, 8, t.line, 1);
        }
        if here {
            b.fill(Rect::new(rect.x, rect.y + 10, 3, rect.h - 20), 1, t.accent);
        }
        let mut name = page.title().to_string();
        if page == Page::Devices && !state.devices.is_empty() {
            name = format!("Devices ({})", state.devices.len());
        }
        b.label(
            Rect::new(rect.x + 16, rect.y, rect.w - 24, rect.h),
            &name,
            14,
            here,
            if here { t.text } else { t.muted },
            Align::Left,
        );
    }
    let (title, _) = status_words(state);
    let dot = if state.run == Run::Running {
        if state.off_console_blocks_sharing() {
            t.warn
        } else {
            t.accent
        }
    } else {
        t.muted
    };
    b.fill(Rect::new(22, HEIGHT - 39, 10, 10), 5, dot);
    b.label(
        Rect::new(42, HEIGHT - 46, SIDE - 54, 24),
        title,
        13,
        false,
        t.muted,
        Align::Left,
    );
}

fn question(b: &mut Builder, confirm: &Confirm) {
    let t = *b.t;

    b.scene.hits.clear();
    b.scene.paints.push(Paint::Scrim {
        rect: Rect::new(0, 0, WIDTH, HEIGHT),
        color: 0x000000,
        alpha: 150,
    });
    let card = Rect::new((WIDTH - 480) / 2, (HEIGHT - 228) / 2, 480, 228);
    b.fill(card, 12, t.surface);
    b.stroke(card, 12, t.line, 1);
    let (title, words, yes, kind) = match confirm {
        Confirm::Clipboard => (
            "Share the whole clipboard?".to_string(),
            "Windows has one clipboard for every app. While a device shares, text you copy anywhere on this PC, passwords included, goes to that device, and what the device copies replaces this PC's clipboard. Locking this PC stops it.".to_string(),
            "Share clipboard",
            Button::Primary,
        ),
        Confirm::RemoteControl => (
            "Allow remote control?".to_string(),
            "The paired device can move the mouse, click and type on this PC, in any app, while it is connected. Locking this PC or turning this off stops input at once.".to_string(),
            "Allow control",
            Button::Primary,
        ),
        Confirm::Remove(device) => (
            format!("Remove {}?", device.name.chars().take(28).collect::<String>()),
            "It is disconnected within a second and refused from then on, for sessions and for pairing. To use it again, first run Sill-win devices restore with its key, then pair it with a new code.".to_string(),
            "Remove device",
            Button::Danger,
        ),
    };
    b.label(
        Rect::new(card.x + 28, card.y + 24, card.w - 56, 28),
        &title,
        18,
        true,
        t.text,
        Align::Left,
    );
    b.para(
        Rect::new(card.x + 28, card.y + 62, card.w - 56, 90),
        &words,
        13,
        t.muted,
    );
    b.button(
        Rect::new(
            card.x + card.w - 28 - 150 - 12 - 100,
            card.y + card.h - 62,
            100,
            38,
        ),
        "Cancel",
        Button::Plain,
        Some(Action::No),
    );
    b.button(
        Rect::new(card.x + card.w - 28 - 150, card.y + card.h - 62, 150, 38),
        yes,
        kind,
        Some(Action::Yes),
    );
}

pub fn build(state: &State, theme: &Theme, hover: Option<usize>, focus: Option<usize>) -> Scene {
    let scene = Scene {
        width: WIDTH,
        height: HEIGHT,
        paints: Vec::new(),
        hits: Vec::new(),
    };
    let asking = state.confirm.is_some();
    let mut b = Builder {
        t: theme,
        scene,
        hover: hover.filter(|_| !asking),
        focus: focus.filter(|_| !asking),
    };
    b.fill(Rect::new(0, 0, WIDTH, HEIGHT), 0, theme.bg);
    sidebar(&mut b, state);
    match state.page {
        Page::Home => home(&mut b, state),
        Page::Sharing => sharing(&mut b, state),
        Page::Network => network(&mut b, state),
        Page::Devices => devices(&mut b, state),
        Page::Privacy => privacy(&mut b, state),
        Page::About => about(&mut b, state),
    }
    if let Some(confirm) = &state.confirm {
        b.hover = hover;
        b.focus = focus;
        question(&mut b, confirm);
    }
    b.scene
}

impl Scene {
    pub fn hit(&self, x: i32, y: i32) -> Option<usize> {
        self.hits.iter().rposition(|h| h.rect.contains(x, y))
    }
}
