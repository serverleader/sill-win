use crate::input::Action;

const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Posted {
    KeyDown(u16),

    KeyUp(u16),

    Char(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsupported {
    Pointer,

    Chord,

    ShiftedNavigation,

    NoCharacter,
}

pub trait Layout {
    fn character(&self, vk: u16, shift: bool) -> Option<u16>;
}

pub fn printing(vk: u16) -> bool {
    matches!(vk, 0x20 | 0x30..=0x39 | 0x41..=0x5A | 0xBA..=0xC0 | 0xDB..=0xDE | 0xE2)
}

pub fn translate(actions: &[Action], layout: &dyn Layout) -> Result<Vec<Posted>, Unsupported> {
    let (mut shift, mut ctrl, mut alt) = (false, false, false);
    let mut out = Vec::with_capacity(actions.len());
    for action in actions {
        match *action {
            Action::Rotate { .. }
            | Action::Zoom { .. }
            | Action::MoveTo { .. }
            | Action::Button { .. }
            | Action::MiddleButton { .. }
            | Action::Wheel { .. } => return Err(Unsupported::Pointer),
            Action::Unicode(unit) => {
                if ctrl || alt {
                    return Err(Unsupported::Chord);
                }
                out.push(Posted::Char(unit));
            }
            Action::Vk { vk: VK_SHIFT, down } => shift = down,
            Action::Vk {
                vk: VK_CONTROL,
                down,
            } => ctrl = down,
            Action::Vk { vk: VK_MENU, down } => alt = down,
            Action::Vk { vk, down: true } => {
                if ctrl || alt {
                    return Err(Unsupported::Chord);
                }
                if printing(vk) {
                    let unit = layout
                        .character(vk, shift)
                        .ok_or(Unsupported::NoCharacter)?;
                    out.push(Posted::Char(unit));
                } else if shift {
                    return Err(Unsupported::ShiftedNavigation);
                } else {
                    out.push(Posted::KeyDown(vk));
                }
            }
            Action::Vk { vk, down: false } => {
                if !printing(vk) {
                    out.push(Posted::KeyUp(vk));
                }
            }
        }
    }
    Ok(out)
}
