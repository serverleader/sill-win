use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Pointer {
        action: PointerAction,
        x: f64,
        y: f64,
    },
    Scroll {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    Magnify {
        phase: PinchPhase,
        x: f64,
        y: f64,
        amount: f64,
    },
    Rotate {
        phase: PinchPhase,
        x: f64,
        y: f64,
        degrees: f64,
    },
    Text(String),

    ScrollPhase,
    Key {
        hid: u16,
        down: bool,
        modifiers: u64,
    },

    InputSource {
        language: Option<String>,
    },

    SpecialKey {
        name: String,
        modifiers: u64,
    },
}

pub fn valid_language_tag(tag: &str) -> bool {
    (1..=35).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinchPhase {
    Began,
    Changed,
    Ended,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerAction {
    Move,
    LeftDown,
    LeftUp,
    RightDown,
    RightUp,
    MiddleDown,
    MiddleUp,
}

fn fraction(v: &Value) -> Option<f64> {
    v.as_f64()
        .filter(|f| f.is_finite() && (0.0..=1.0).contains(f))
}

pub fn parse_event(payload: &[u8]) -> Option<Event> {
    let v: Value = serde_json::from_slice(payload).ok()?;
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    let (name, body) = o.iter().next()?;
    match name.as_str() {
        "pointer" => {
            let action = match body.get("_0")?.as_str()? {
                "move" => PointerAction::Move,
                "leftDown" => PointerAction::LeftDown,
                "leftUp" => PointerAction::LeftUp,
                "rightDown" => PointerAction::RightDown,
                "rightUp" => PointerAction::RightUp,
                "middleDown" => PointerAction::MiddleDown,
                "middleUp" => PointerAction::MiddleUp,
                _ => return None,
            };
            Some(Event::Pointer {
                action,
                x: fraction(body.get("x")?)?,
                y: fraction(body.get("y")?)?,
            })
        }
        "scroll" => {
            let delta = |k: &str| {
                body.get(k)?
                    .as_f64()
                    .filter(|f| f.is_finite() && f.abs() <= 16.0)
            };
            Some(Event::Scroll {
                x: fraction(body.get("x")?)?,
                y: fraction(body.get("y")?)?,
                dx: delta("dx")?,
                dy: delta("dy")?,
            })
        }
        "magnify" | "rotate" => {
            let phase = match body.get("_0")?.as_str()? {
                "began" => PinchPhase::Began,
                "changed" => PinchPhase::Changed,
                "ended" => PinchPhase::Ended,
                _ => return None,
            };
            let x = fraction(body.get("x")?)?;
            let y = fraction(body.get("y")?)?;
            if name == "magnify" {
                Some(Event::Magnify {
                    phase,
                    x,
                    y,
                    amount: body.get("amount")?.as_f64()?,
                })
            } else {
                Some(Event::Rotate {
                    phase,
                    x,
                    y,
                    degrees: body.get("degrees")?.as_f64()?,
                })
            }
        }
        "text" => {
            let text = body.get("_0")?.as_str()?;
            (text.chars().count() <= 4096).then(|| Event::Text(text.to_string()))
        }
        "scrollGesture" => Some(Event::ScrollPhase),
        "key" => Some(Event::Key {
            hid: u16::try_from(body.get("hidUsage")?.as_u64()?).ok()?,
            down: body.get("down")?.as_bool()?,
            modifiers: body.get("modifiers")?.as_u64()?,
        }),
        "inputSource" => {
            let language = match body.get("language") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let s = v.as_str()?;
                    if !valid_language_tag(s) {
                        return None;
                    }
                    Some(s.to_string())
                }
            };
            Some(Event::InputSource { language })
        }
        "specialKey" => {
            let name = body.get("name")?.as_str()?;
            if name.is_empty() || name.len() > 64 {
                return None;
            }
            Some(Event::SpecialKey {
                name: name.to_string(),
                modifiers: body.get("modifiers")?.as_u64()?,
            })
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowFacts {
    pub same_window: bool,
    pub visible: bool,
    pub minimized: bool,

    pub foreground: bool,

    pub session_active: bool,

    pub elevated: bool,

    pub rect: Rect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    MoveTo {
        x: i32,
        y: i32,
    },
    Button {
        left: bool,
        down: bool,
    },
    MiddleButton {
        down: bool,
    },
    Wheel {
        vertical: i32,
        horizontal: i32,
    },
    Vk {
        vk: u16,
        down: bool,
    },
    Zoom {
        x: i32,
        y: i32,
        delta: i16,
    },
    Rotate {
        x: i32,
        y: i32,
        phase: PinchPhase,
        degrees: f64,
    },
    Unicode(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    SessionInactive,
    WindowGone,
    NotVisible,
    Elevated,
    NotForeground,
    Covered,
    OutsideWindow,
    BlockedShortcut,
    UnknownKey,
}

pub trait HitTest {
    fn target_at(&self, x: i32, y: i32) -> bool;
}

const MOD_SHIFT: u64 = 1 << 17;
const MOD_CONTROL: u64 = 1 << 18;
const MOD_ALT: u64 = 1 << 19;
const MOD_COMMAND: u64 = 1 << 20;

const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_ESCAPE: u16 = 0x1B;
const VK_F4: u16 = 0x73;
const VK_LSHIFT: u16 = 0xA0;
const VK_RSHIFT: u16 = 0xA1;
const VK_LCONTROL: u16 = 0xA2;
const VK_RCONTROL: u16 = 0xA3;
const VK_LMENU: u16 = 0xA4;
const VK_RMENU: u16 = 0xA5;

pub fn modifier_hid_to_vk(hid: u16) -> Option<u16> {
    Some(match hid {
        0xE0 | 0xE3 => VK_LCONTROL,
        0xE1 => VK_LSHIFT,
        0xE2 => VK_LMENU,
        0xE4 | 0xE7 => VK_RCONTROL,
        0xE5 => VK_RSHIFT,
        0xE6 => VK_RMENU,
        _ => return None,
    })
}

pub fn hid_to_vk(hid: u16) -> Option<u16> {
    Some(match hid {
        0x04..=0x1D => 0x41 + (hid - 0x04),
        0x1E..=0x26 => 0x31 + (hid - 0x1E),
        0x27 => 0x30,
        0x28 | 0x58 => VK_RETURN,
        0x29 => VK_ESCAPE,
        0x2A => VK_BACK,
        0x2B => VK_TAB,
        0x2C => 0x20,
        0x2D => 0xBD,
        0x2E => 0xBB,
        0x2F => 0xDB,
        0x30 => 0xDD,
        0x64 => 0xE2,
        0x31 | 0x32 => 0xDC,
        0x33 => 0xBA,
        0x34 => 0xDE,
        0x35 => 0xC0,
        0x36 => 0xBC,
        0x37 => 0xBE,
        0x38 => 0xBF,
        0x3A..=0x45 => 0x70 + (hid - 0x3A),
        0x49 => 0x2D,
        0x4A => 0x24,
        0x4B => 0x21,
        0x4C => 0x2E,
        0x4D => 0x23,
        0x4E => 0x22,
        0x4F => 0x27,
        0x50 => 0x25,
        0x51 => 0x28,
        0x52 => 0x26,
        _ => return None,
    })
}

fn blocked(vk: u16, ctrl: bool, alt: bool) -> bool {
    (alt && matches!(vk, VK_TAB | VK_ESCAPE | VK_F4 | 0x20))
        || (ctrl && vk == VK_ESCAPE)
        || (ctrl && alt && vk == 0x2E)
}

fn blocked_desktop(vk: u16, ctrl: bool, alt: bool) -> bool {
    ctrl && alt && vk == 0x2E
}

pub fn is_release_only(actions: &[Action]) -> bool {
    !actions.is_empty()
        && actions.iter().all(|a| {
            matches!(
                a,
                Action::Button { down: false, .. }
                    | Action::MiddleButton { down: false }
                    | Action::Vk { down: false, .. }
            )
        })
}

#[derive(Clone, Default)]
pub struct InputGate {
    magnifying: bool,
    keys: BTreeSet<u16>,

    standalone_modifiers: BTreeSet<u16>,
    left: bool,
    right: bool,
    middle: bool,
}

impl InputGate {
    pub fn check(facts: &WindowFacts) -> Result<(), Refusal> {
        if !facts.session_active {
            Err(Refusal::SessionInactive)
        } else if !facts.same_window {
            Err(Refusal::WindowGone)
        } else if !facts.visible || facts.minimized {
            Err(Refusal::NotVisible)
        } else if facts.elevated {
            Err(Refusal::Elevated)
        } else if facts.rect.width <= 0 || facts.rect.height <= 0 {
            Err(Refusal::NotVisible)
        } else {
            Ok(())
        }
    }

    pub fn point(rect: Rect, x: f64, y: f64) -> (i32, i32) {
        let px = (x * f64::from(rect.width - 1)).round() as i32;
        let py = (y * f64::from(rect.height - 1)).round() as i32;
        (rect.left.saturating_add(px), rect.top.saturating_add(py))
    }

    pub fn release_all(&mut self) -> Vec<Action> {
        let mut out = Vec::new();
        self.magnifying = false;
        if std::mem::take(&mut self.left) {
            out.push(Action::Button {
                left: true,
                down: false,
            });
        }
        if std::mem::take(&mut self.right) {
            out.push(Action::Button {
                left: false,
                down: false,
            });
        }
        if std::mem::take(&mut self.middle) {
            out.push(Action::MiddleButton { down: false });
        }
        for vk in std::mem::take(&mut self.keys).into_iter().rev() {
            out.push(Action::Vk { vk, down: false });
        }
        let mut released_mod_vks = BTreeSet::new();
        for hid in std::mem::take(&mut self.standalone_modifiers)
            .into_iter()
            .rev()
        {
            if let Some(vk) = modifier_hid_to_vk(hid) {
                if released_mod_vks.insert(vk) {
                    out.push(Action::Vk { vk, down: false });
                }
            }
        }
        out
    }

    fn standalone_vk_held(&self, vk: u16) -> bool {
        self.standalone_modifiers
            .iter()
            .any(|&h| modifier_hid_to_vk(h) == Some(vk))
    }

    fn decide_remote_key(
        &mut self,
        hid: u16,
        down: bool,
        modifiers: u64,
        desktop: bool,
    ) -> Result<Vec<Action>, (Refusal, Vec<Action>)> {
        if let Some(mod_vk) = modifier_hid_to_vk(hid) {
            if down {
                let already_vk = self.standalone_vk_held(mod_vk);
                if !self.standalone_modifiers.insert(hid) || already_vk {
                    return Ok(Vec::new());
                }
                return Ok(vec![Action::Vk {
                    vk: mod_vk,
                    down: true,
                }]);
            }
            if !self.standalone_modifiers.remove(&hid) || self.standalone_vk_held(mod_vk) {
                return Ok(Vec::new());
            }
            return Ok(vec![Action::Vk {
                vk: mod_vk,
                down: false,
            }]);
        }
        let Some(vk) = hid_to_vk(hid) else {
            return Err((Refusal::UnknownKey, self.release_all()));
        };
        if !down {
            if !self.keys.remove(&vk) {
                return Ok(Vec::new());
            }
            return Ok(vec![Action::Vk { vk, down: false }]);
        }
        let held_shift = self.standalone_vk_held(VK_LSHIFT) || self.standalone_vk_held(VK_RSHIFT);
        let held_ctrl =
            self.standalone_vk_held(VK_LCONTROL) || self.standalone_vk_held(VK_RCONTROL);
        let held_alt = self.standalone_vk_held(VK_LMENU) || self.standalone_vk_held(VK_RMENU);

        let want_shift = modifiers & MOD_SHIFT != 0;
        let want_ctrl = modifiers & (MOD_CONTROL | MOD_COMMAND) != 0;
        let want_alt = modifiers & MOD_ALT != 0;

        let effective_ctrl = want_ctrl || held_ctrl;
        let effective_alt = want_alt || held_alt;
        let is_blocked = if desktop {
            blocked_desktop(vk, effective_ctrl, effective_alt)
        } else {
            blocked(vk, effective_ctrl, effective_alt)
        };
        if is_blocked {
            return Err((Refusal::BlockedShortcut, self.release_all()));
        }

        let mut wrap = Vec::new();
        if want_shift && !held_shift {
            wrap.push(VK_SHIFT);
        }
        if want_ctrl && !held_ctrl {
            wrap.push(VK_CONTROL);
        }
        if want_alt && !held_alt {
            wrap.push(VK_MENU);
        }
        let mut out: Vec<Action> = wrap
            .iter()
            .map(|m| Action::Vk { vk: *m, down: true })
            .collect();
        out.push(Action::Vk { vk, down: true });
        out.extend(wrap.iter().rev().map(|m| Action::Vk {
            vk: *m,
            down: false,
        }));
        self.keys.insert(vk);
        Ok(out)
    }

    pub fn decide_remote_window(
        &mut self,
        event: &Event,
        facts: &WindowFacts,
        hit: &dyn HitTest,
    ) -> Result<Vec<Action>, (Refusal, Vec<Action>)> {
        if let Event::Key {
            hid,
            down,
            modifiers,
        } = event
        {
            if let Err(r) = Self::check(facts) {
                return Err((r, self.release_all()));
            }
            if !facts.foreground {
                return Err((Refusal::NotForeground, self.release_all()));
            }
            return self.decide_remote_key(*hid, *down, *modifiers, false);
        }
        self.decide(event, facts, hit)
    }

    pub fn decide(
        &mut self,
        event: &Event,
        facts: &WindowFacts,
        hit: &dyn HitTest,
    ) -> Result<Vec<Action>, (Refusal, Vec<Action>)> {
        if let Err(r) = Self::check(facts) {
            return Err((r, self.release_all()));
        }

        if !facts.foreground {
            return Err((Refusal::NotForeground, self.release_all()));
        }
        match event {
            Event::ScrollPhase | Event::InputSource { .. } | Event::SpecialKey { .. } => {
                Ok(Vec::new())
            }
            Event::Pointer { action, x, y } => {
                if !facts.foreground {
                    return Err((Refusal::NotForeground, self.release_all()));
                }
                if !x.is_finite()
                    || !y.is_finite()
                    || !(0.0..=1.0).contains(x)
                    || !(0.0..=1.0).contains(y)
                    || facts.rect.left.checked_add(facts.rect.width - 1).is_none()
                    || facts.rect.top.checked_add(facts.rect.height - 1).is_none()
                {
                    return Err((Refusal::OutsideWindow, self.release_all()));
                }
                let (px, py) = Self::point(facts.rect, *x, *y);
                if !hit.target_at(px, py) {
                    return Err((Refusal::Covered, self.release_all()));
                }
                let mut out = vec![Action::MoveTo { x: px, y: py }];
                match action {
                    PointerAction::Move => {}
                    PointerAction::LeftDown => {
                        if self.left {
                            return Ok(Vec::new());
                        }
                        self.left = true;
                        out.push(Action::Button {
                            left: true,
                            down: true,
                        });
                    }
                    PointerAction::RightDown => {
                        self.right = true;
                        out.push(Action::Button {
                            left: false,
                            down: true,
                        });
                    }
                    PointerAction::LeftUp => {
                        if !std::mem::take(&mut self.left) {
                            return Ok(Vec::new());
                        }
                        out.push(Action::Button {
                            left: true,
                            down: false,
                        });
                    }
                    PointerAction::RightUp => {
                        if !std::mem::take(&mut self.right) {
                            return Ok(Vec::new());
                        }
                        out.push(Action::Button {
                            left: false,
                            down: false,
                        });
                    }
                    PointerAction::MiddleDown => {
                        if self.middle {
                            return Ok(Vec::new());
                        }
                        self.middle = true;
                        out.push(Action::MiddleButton { down: true });
                    }
                    PointerAction::MiddleUp => {
                        if !std::mem::take(&mut self.middle) {
                            return Ok(Vec::new());
                        }
                        out.push(Action::MiddleButton { down: false });
                    }
                }
                Ok(out)
            }
            Event::Scroll { x, y, .. }
            | Event::Magnify { x, y, .. }
            | Event::Rotate { x, y, .. } => {
                if !x.is_finite()
                    || !y.is_finite()
                    || !(0.0..=1.0).contains(x)
                    || !(0.0..=1.0).contains(y)
                    || facts.rect.left.checked_add(facts.rect.width - 1).is_none()
                    || facts.rect.top.checked_add(facts.rect.height - 1).is_none()
                {
                    return Err((Refusal::OutsideWindow, self.release_all()));
                }
                let (px, py) = Self::point(facts.rect, *x, *y);
                if !hit.target_at(px, py) {
                    return Err((Refusal::Covered, self.release_all()));
                }
                if let Event::Magnify { phase, amount, .. } = event {
                    if *phase == PinchPhase::Began {
                        self.magnifying = true;
                    }
                    let active = self.magnifying;
                    if *phase == PinchPhase::Ended {
                        self.magnifying = false;
                    }
                    let delta = (amount.clamp(-1., 1.) * 120.).round() as i16;
                    return Ok(if active && delta != 0 {
                        vec![Action::Zoom {
                            x: px,
                            y: py,
                            delta,
                        }]
                    } else {
                        vec![]
                    });
                }
                if let Event::Rotate { phase, degrees, .. } = event {
                    return Ok(vec![Action::Rotate {
                        x: px,
                        y: py,
                        phase: *phase,
                        degrees: *degrees,
                    }]);
                }
                let Event::Scroll { dx, dy, .. } = event else {
                    return Ok(vec![]);
                };
                let lines = |d: f64, size: i32| {
                    (d * f64::from(size) / 40.0 * 120.0)
                        .round()
                        .clamp(-1200.0, 1200.0) as i32
                };
                Ok(vec![
                    Action::MoveTo { x: px, y: py },
                    Action::Wheel {
                        vertical: lines(*dy, facts.rect.height),
                        horizontal: -lines(*dx, facts.rect.width),
                    },
                ])
            }
            Event::Text(text) => {
                let mut out = Vec::new();
                let mut chars = text.chars().peekable();
                while let Some(c) = chars.next() {
                    if c == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    match c {
                        '\n' | '\r' => push_tap(&mut out, VK_RETURN),
                        '\t' => push_tap(&mut out, VK_TAB),
                        '\u{8}' => push_tap(&mut out, VK_BACK),
                        c if c.is_control() => {}
                        c => {
                            let mut units = [0u16; 2];
                            out.extend(
                                c.encode_utf16(&mut units)
                                    .iter()
                                    .map(|u| Action::Unicode(*u)),
                            );
                        }
                    }
                }
                Ok(out)
            }
            Event::Key {
                hid,
                down,
                modifiers,
            } => {
                if (0xE0..=0xE7).contains(hid) {
                    return Ok(Vec::new());
                }
                let Some(vk) = hid_to_vk(*hid) else {
                    return Err((Refusal::UnknownKey, self.release_all()));
                };
                if !*down {
                    if !self.keys.remove(&vk) {
                        return Ok(Vec::new());
                    }
                    return Ok(vec![Action::Vk { vk, down: false }]);
                }
                let ctrl = modifiers & (MOD_CONTROL | MOD_COMMAND) != 0;
                let alt = modifiers & MOD_ALT != 0;
                if blocked(vk, ctrl, alt) {
                    return Err((Refusal::BlockedShortcut, self.release_all()));
                }
                let mut wrap = Vec::new();
                if modifiers & MOD_SHIFT != 0 {
                    wrap.push(VK_SHIFT);
                }
                if ctrl {
                    wrap.push(VK_CONTROL);
                }
                if alt {
                    wrap.push(VK_MENU);
                }
                let mut out: Vec<Action> = wrap
                    .iter()
                    .map(|m| Action::Vk { vk: *m, down: true })
                    .collect();
                out.push(Action::Vk { vk, down: true });

                out.extend(wrap.iter().rev().map(|m| Action::Vk {
                    vk: *m,
                    down: false,
                }));
                self.keys.insert(vk);
                Ok(out)
            }
        }
    }

    pub fn decide_desktop(
        &mut self,
        event: &Event,
        session_active: bool,
        rect: Rect,
    ) -> Result<Vec<Action>, (Refusal, Vec<Action>)> {
        if !session_active {
            return Err((Refusal::SessionInactive, self.release_all()));
        }
        if rect.width <= 0 || rect.height <= 0 {
            return Err((Refusal::NotVisible, self.release_all()));
        }
        match event {
            Event::ScrollPhase | Event::InputSource { .. } | Event::SpecialKey { .. } => {
                Ok(Vec::new())
            }
            Event::Pointer { action, x, y } => {
                if !x.is_finite()
                    || !y.is_finite()
                    || !(0.0..=1.0).contains(x)
                    || !(0.0..=1.0).contains(y)
                    || rect.left.checked_add(rect.width - 1).is_none()
                    || rect.top.checked_add(rect.height - 1).is_none()
                {
                    return Err((Refusal::OutsideWindow, self.release_all()));
                }
                let (px, py) = Self::point(rect, *x, *y);
                let mut out = vec![Action::MoveTo { x: px, y: py }];
                match action {
                    PointerAction::Move => {}
                    PointerAction::LeftDown => {
                        if self.left {
                            return Ok(Vec::new());
                        }
                        self.left = true;
                        out.push(Action::Button {
                            left: true,
                            down: true,
                        });
                    }
                    PointerAction::RightDown => {
                        if self.right {
                            return Ok(Vec::new());
                        }
                        self.right = true;
                        out.push(Action::Button {
                            left: false,
                            down: true,
                        });
                    }
                    PointerAction::LeftUp => {
                        if !std::mem::take(&mut self.left) {
                            return Ok(Vec::new());
                        }
                        out.push(Action::Button {
                            left: true,
                            down: false,
                        });
                    }
                    PointerAction::RightUp => {
                        if !std::mem::take(&mut self.right) {
                            return Ok(Vec::new());
                        }
                        out.push(Action::Button {
                            left: false,
                            down: false,
                        });
                    }
                    PointerAction::MiddleDown => {
                        if self.middle {
                            return Ok(Vec::new());
                        }
                        self.middle = true;
                        out.push(Action::MiddleButton { down: true });
                    }
                    PointerAction::MiddleUp => {
                        if !std::mem::take(&mut self.middle) {
                            return Ok(Vec::new());
                        }
                        out.push(Action::MiddleButton { down: false });
                    }
                }
                Ok(out)
            }
            Event::Scroll { x, y, .. }
            | Event::Magnify { x, y, .. }
            | Event::Rotate { x, y, .. } => {
                if !x.is_finite()
                    || !y.is_finite()
                    || !(0.0..=1.0).contains(x)
                    || !(0.0..=1.0).contains(y)
                    || rect.left.checked_add(rect.width - 1).is_none()
                    || rect.top.checked_add(rect.height - 1).is_none()
                {
                    return Err((Refusal::OutsideWindow, self.release_all()));
                }
                let (px, py) = Self::point(rect, *x, *y);
                if let Event::Magnify { phase, amount, .. } = event {
                    if *phase == PinchPhase::Began {
                        self.magnifying = true;
                    }
                    let active = self.magnifying;
                    if *phase == PinchPhase::Ended {
                        self.magnifying = false;
                    }
                    let delta = (amount.clamp(-1., 1.) * 120.).round() as i16;
                    return Ok(if active && delta != 0 {
                        vec![Action::Zoom {
                            x: px,
                            y: py,
                            delta,
                        }]
                    } else {
                        vec![]
                    });
                }
                if let Event::Rotate { phase, degrees, .. } = event {
                    return Ok(vec![Action::Rotate {
                        x: px,
                        y: py,
                        phase: *phase,
                        degrees: *degrees,
                    }]);
                }
                let Event::Scroll { dx, dy, .. } = event else {
                    return Ok(vec![]);
                };
                let lines = |d: f64, size: i32| {
                    (d * f64::from(size) / 40.0 * 120.0)
                        .round()
                        .clamp(-1200.0, 1200.0) as i32
                };
                Ok(vec![
                    Action::MoveTo { x: px, y: py },
                    Action::Wheel {
                        vertical: lines(*dy, rect.height),
                        horizontal: -lines(*dx, rect.width),
                    },
                ])
            }
            Event::Text(text) => {
                let mut out = Vec::new();
                let mut chars = text.chars().peekable();
                while let Some(c) = chars.next() {
                    if c == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    match c {
                        '\n' | '\r' => push_tap(&mut out, VK_RETURN),
                        '\t' => push_tap(&mut out, VK_TAB),
                        '\u{8}' => push_tap(&mut out, VK_BACK),
                        c if c.is_control() => {}
                        c => {
                            let mut units = [0u16; 2];
                            out.extend(
                                c.encode_utf16(&mut units)
                                    .iter()
                                    .map(|u| Action::Unicode(*u)),
                            );
                        }
                    }
                }
                Ok(out)
            }
            Event::Key {
                hid,
                down,
                modifiers,
            } => self.decide_remote_key(*hid, *down, *modifiers, true),
        }
    }
}

fn push_tap(out: &mut Vec<Action>, vk: u16) {
    out.push(Action::Vk { vk, down: true });
    out.push(Action::Vk { vk, down: false });
}
