use crate::input::Event;
use std::time::{Duration, Instant};

const DELAY: Duration = Duration::from_millis(400);
const INTERVAL: Duration = Duration::from_millis(50);
pub const SILENCE: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct KeyRepeat {
    held: Option<Held>,
    modifiers: u8,
}

struct Held {
    hid: u16,
    carried: u64,
    due: Instant,
    first: bool,
}

impl KeyRepeat {
    pub fn stop(&mut self) {
        *self = Self::default();
    }

    pub fn posted(&mut self, event: &Event, now: Instant) {
        match *event {
            Event::Key {
                hid,
                down,
                modifiers,
            } => {
                if (0xe0..=0xe7).contains(&hid) {
                    let bit = 1 << (hid - 0xe0);
                    if down {
                        self.modifiers |= bit
                    } else {
                        self.modifiers &= !bit;
                        if let Some(h) = &mut self.held {
                            h.carried &= !modifier_flag(hid);
                        }
                    }
                } else if down {
                    self.held = (!matches!(hid, 0x39 | 0x7f..=0x81)).then_some(Held {
                        hid,
                        carried: modifiers,
                        due: now + DELAY,
                        first: true,
                    });
                } else if self.held.as_ref().is_some_and(|h| h.hid == hid) {
                    self.held = None;
                }
            }
            Event::Text(_) | Event::Magnify { .. } | Event::Rotate { .. } => self.held = None,
            _ => {}
        }
    }

    pub fn heard(&mut self, previous: Instant, now: Instant) {
        if now.duration_since(previous) > SILENCE {
            if let Some(h) = &mut self.held {
                h.due = now + DELAY;
                h.first = true;
            }
        }
    }

    pub fn tick(&mut self, now: Instant, heard: Instant) -> Option<Event> {
        let h = self.held.as_mut()?;
        if now.saturating_duration_since(heard) > SILENCE {
            return None;
        }
        if now < h.due || (h.first && heard <= h.due - Duration::from_millis(300)) {
            return None;
        }
        h.first = false;
        h.due = (h.due + INTERVAL).max(now + INTERVAL / 2);
        let mut modifiers = h.carried;
        for i in 0..8 {
            if self.modifiers & (1 << i) != 0 {
                modifiers |= modifier_flag(0xe0 + i);
            }
        }
        Some(Event::Key {
            hid: h.hid,
            down: true,
            modifiers,
        })
    }
}

fn modifier_flag(hid: u16) -> u64 {
    1 << [18, 17, 19, 20][usize::from(hid % 4)]
}
