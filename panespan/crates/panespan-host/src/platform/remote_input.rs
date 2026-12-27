use panespan_core::input::{is_release_only, Action, Event, Rect};
use std::time::{Duration, Instant};

const VK_CONTROL: u16 = 0x11;
const VK_LCONTROL: u16 = 0xA2;
const VK_RCONTROL: u16 = 0xA3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoteEvent {
    MoveAbs { dx: i32, dy: i32 },
    MouseButton { button: MouseButton, down: bool },
    Wheel { vertical: i32, horizontal: i32 },
    Key { vk: u16, down: bool, extended: bool },

    UnicodeDown(u16),

    UnicodeUp(u16),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RemoteHeld {
    buttons: Vec<MouseButton>,
    keys: Vec<(u16, bool)>,
    unicode: Vec<u16>,
}

impl RemoteHeld {
    pub(crate) fn is_empty(&self) -> bool {
        self.buttons.is_empty() && self.keys.is_empty() && self.unicode.is_empty()
    }

    pub(crate) fn is_key_down(&self, vk: u16) -> bool {
        self.keys.iter().any(|&(k, _)| k == vk)
    }

    pub(crate) fn record_emitted(&mut self, event: RemoteEvent) {
        match event {
            RemoteEvent::MouseButton { button, down: true } => {
                if !self.buttons.contains(&button) {
                    self.buttons.push(button);
                }
            }
            RemoteEvent::MouseButton {
                button,
                down: false,
            } => {
                self.buttons.retain(|&b| b != button);
            }
            RemoteEvent::Key {
                vk,
                down: true,
                extended,
            } => {
                if !self.keys.iter().any(|&(k, _)| k == vk) {
                    self.keys.push((vk, extended));
                }
            }
            RemoteEvent::Key {
                vk, down: false, ..
            } => {
                self.keys.retain(|&(k, _)| k != vk);
            }
            RemoteEvent::UnicodeDown(unit) => {
                self.unicode.push(unit);
            }
            RemoteEvent::UnicodeUp(unit) => {
                if let Some(pos) = self.unicode.iter().rposition(|&u| u == unit) {
                    self.unicode.remove(pos);
                }
            }
            RemoteEvent::MoveAbs { .. } | RemoteEvent::Wheel { .. } => {}
        }
    }

    pub(crate) fn pending_releases(&self) -> Vec<RemoteEvent> {
        let mut out = Vec::with_capacity(self.buttons.len() + self.unicode.len() + self.keys.len());
        for &button in self.buttons.iter().rev() {
            out.push(RemoteEvent::MouseButton {
                button,
                down: false,
            });
        }
        for &unit in self.unicode.iter().rev() {
            out.push(RemoteEvent::UnicodeUp(unit));
        }
        for &(vk, extended) in self.keys.iter().rev() {
            out.push(RemoteEvent::Key {
                vk,
                down: false,
                extended,
            });
        }
        out
    }

    pub(crate) fn merge_from(&mut self, other: &mut RemoteHeld) {
        for button in other.buttons.drain(..) {
            if !self.buttons.contains(&button) {
                self.buttons.push(button);
            }
        }
        for (vk, extended) in other.keys.drain(..) {
            if !self.keys.iter().any(|&(k, _)| k == vk) {
                self.keys.push((vk, extended));
            }
        }
        self.unicode.extend(other.unicode.drain(..));
    }

    pub(crate) fn describe(&self) -> String {
        let mut items =
            Vec::with_capacity(self.buttons.len() + self.keys.len() + self.unicode.len());
        for button in &self.buttons {
            items.push(format!("{button:?} button"));
        }
        for &(vk, _) in &self.keys {
            items.push(format!("vk 0x{vk:02X}"));
        }
        for &unit in &self.unicode {
            items.push(format!("U+{unit:04X}"));
        }
        if items.is_empty() {
            "none".into()
        } else {
            items.join(", ")
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RemoteLedger {
    pub(crate) active_owner: Option<usize>,

    pub(crate) active: RemoteHeld,

    pub(crate) pending: RemoteHeld,
}

impl RemoteLedger {
    pub(crate) fn is_empty(&self) -> bool {
        self.active.is_empty() && self.pending.is_empty()
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn retire_active(&mut self) {
        self.active_owner = None;
        let mut active = std::mem::take(&mut self.active);
        self.pending.merge_from(&mut active);
    }

    pub(crate) fn retire_owner(&mut self, owner: usize) {
        if self.active_owner == Some(owner) {
            self.retire_active();
        }
    }
}

pub(crate) trait RemoteTarget {
    fn allowed(&self, release_only: bool) -> bool;

    fn virtual_desktop(&self) -> Option<Rect>;

    fn send(&self, event: RemoteEvent) -> bool;
}

pub(crate) fn virtual_desktop_absolute(
    px: i32,
    py: i32,
    virtual_screen: Rect,
) -> Option<(i32, i32)> {
    if virtual_screen.width <= 0 || virtual_screen.height <= 0 {
        return None;
    }
    let rx = i64::from(px) - i64::from(virtual_screen.left);
    let ry = i64::from(py) - i64::from(virtual_screen.top);
    let vw = i64::from(virtual_screen.width);
    let vh = i64::from(virtual_screen.height);
    if rx < 0 || rx >= vw || ry < 0 || ry >= vh {
        return None;
    }
    let dx = ((rx * 65_536 + 32_768) / vw).clamp(0, 65_535) as i32;
    let dy = ((ry * 65_536 + 32_768) / vh).clamp(0, 65_535) as i32;
    Some((dx, dy))
}

pub(crate) fn is_extended_vk(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x6F | 0xA3 | 0xA5)
}

pub(crate) fn translate(
    actions: &[Action],
    virtual_screen: Option<Rect>,
    ctrl_already_down: bool,
) -> Option<Vec<RemoteEvent>> {
    let mut out = Vec::with_capacity(actions.len());
    for action in actions {
        match *action {
            Action::MoveTo { x, y } => {
                let (dx, dy) = virtual_desktop_absolute(x, y, virtual_screen?)?;
                out.push(RemoteEvent::MoveAbs { dx, dy });
            }
            Action::Button { left, down } => {
                out.push(RemoteEvent::MouseButton {
                    button: if left {
                        MouseButton::Left
                    } else {
                        MouseButton::Right
                    },
                    down,
                });
            }
            Action::MiddleButton { down } => {
                out.push(RemoteEvent::MouseButton {
                    button: MouseButton::Middle,
                    down,
                });
            }
            Action::Wheel {
                vertical,
                horizontal,
            } => {
                if vertical != 0 || horizontal != 0 {
                    out.push(RemoteEvent::Wheel {
                        vertical,
                        horizontal,
                    });
                }
            }
            Action::Zoom { x, y, delta } => {
                let (dx, dy) = virtual_desktop_absolute(x, y, virtual_screen?)?;
                out.push(RemoteEvent::MoveAbs { dx, dy });
                if delta != 0 {
                    if !ctrl_already_down {
                        out.push(RemoteEvent::Key {
                            vk: VK_CONTROL,
                            down: true,
                            extended: false,
                        });
                    }
                    out.push(RemoteEvent::Wheel {
                        vertical: i32::from(delta),
                        horizontal: 0,
                    });
                    if !ctrl_already_down {
                        out.push(RemoteEvent::Key {
                            vk: VK_CONTROL,
                            down: false,
                            extended: false,
                        });
                    }
                }
            }
            Action::Rotate { .. } => {}
            Action::Vk { vk, down } => {
                out.push(RemoteEvent::Key {
                    vk,
                    down,
                    extended: is_extended_vk(vk),
                });
            }
            Action::Unicode(unit) => {
                out.push(RemoteEvent::UnicodeDown(unit));
                out.push(RemoteEvent::UnicodeUp(unit));
            }
        }
    }
    Some(out)
}

pub(crate) fn deliver_tracked<T: RemoteTarget>(
    enabled: bool,
    target: &T,
    actions: &[Action],
    held: &mut RemoteHeld,
    auth: &dyn Fn(bool) -> bool,
) -> bool {
    if !enabled {
        return false;
    }
    let release_only = is_release_only(actions);
    if !auth(release_only) || !target.allowed(release_only) {
        return false;
    }
    if actions.is_empty() {
        return true;
    }
    let needs_desktop = actions
        .iter()
        .any(|a| matches!(a, Action::MoveTo { .. } | Action::Zoom { .. }));
    let virtual_screen = if needs_desktop {
        let Some(vs) = target.virtual_desktop() else {
            return false;
        };
        Some(vs)
    } else {
        None
    };
    let ctrl_already_down = held.is_key_down(VK_CONTROL)
        || held.is_key_down(VK_LCONTROL)
        || held.is_key_down(VK_RCONTROL);
    let Some(events) = translate(actions, virtual_screen, ctrl_already_down) else {
        return false;
    };
    for event in events {
        if !auth(release_only) || !target.allowed(release_only) || !target.send(event) {
            return false;
        }
        held.record_emitted(event);
    }
    true
}

pub(crate) fn flush_held<T: RemoteTarget>(
    enabled: bool,
    target: &T,
    held: &mut RemoteHeld,
) -> bool {
    if !enabled {
        return false;
    }
    if held.is_empty() {
        return true;
    }
    if !target.allowed(true) {
        return false;
    }
    for event in held.pending_releases() {
        if !target.allowed(true) || !target.send(event) {
            return false;
        }
        held.record_emitted(event);
    }
    held.is_empty()
}

#[derive(Clone, Debug)]
pub(crate) struct PointerControl {
    host_owns: bool,
    sill_until: Option<Instant>,
    last: Option<(i32, i32)>,
    previous_at: Option<Instant>,
}

impl Default for PointerControl {
    fn default() -> Self {
        Self {
            host_owns: true,
            sill_until: None,
            last: None,
            previous_at: None,
        }
    }
}

impl PointerControl {
    pub(crate) const SETTLE: Duration = Duration::from_millis(250);

    const MIN_MOVE_SQ: i64 = 4;

    pub(crate) fn host_owns(&self) -> bool {
        self.host_owns
    }

    pub(crate) fn reset(&mut self) {
        self.host_owns = true;
        self.sill_until = None;
        self.last = None;
        self.previous_at = None;
    }

    pub(crate) fn moves_pointer(event: &Event) -> bool {
        matches!(
            event,
            Event::Pointer { .. }
                | Event::Scroll { .. }
                | Event::ScrollPhase
                | Event::Magnify { .. }
                | Event::Rotate { .. }
        )
    }

    pub(crate) fn input_arrived(&mut self, moves_pointer: bool, now: Instant) {
        self.host_owns = false;
        if moves_pointer {
            self.sill_moved(now);
        }
    }

    pub(crate) fn sill_moved(&mut self, now: Instant) {
        let until = now + Self::SETTLE;
        self.sill_until = Some(self.sill_until.map_or(until, |prev| prev.max(until)));
    }

    pub(crate) fn read(&mut self, pos: (i32, i32), now: Instant) -> bool {
        let watched = self
            .previous_at
            .is_some_and(|prev| now.saturating_duration_since(prev) <= Self::SETTLE);
        self.previous_at = Some(now);
        let Some(from) = self.last else {
            self.last = Some(pos);
            return false;
        };
        if !watched {
            self.last = Some(pos);
            return false;
        }
        if self.sill_until.is_some_and(|until| now < until) {
            self.last = Some(pos);
            return false;
        }
        let dx = i64::from(pos.0) - i64::from(from.0);
        let dy = i64::from(pos.1) - i64::from(from.1);
        if dx * dx + dy * dy < Self::MIN_MOVE_SQ {
            return false;
        }
        self.last = Some(pos);
        let handed_over = !self.host_owns;
        self.host_owns = true;
        handed_over
    }
}
