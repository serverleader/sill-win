use crate::messages::LockState;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct PrivacyOptions {
    pub lock: bool,
    pub lock_delay: u64,
    pub lock_away_only: bool,
    pub darken: bool,
    pub darken_delay: u64,
    pub darken_away_only: bool,
}
impl Default for PrivacyOptions {
    fn default() -> Self {
        Self {
            lock: false,
            lock_delay: 30,
            lock_away_only: false,
            darken: false,
            darken_delay: 5,
            darken_away_only: false,
        }
    }
}

#[derive(Default)]
pub struct Privacy {
    pub options: PrivacyOptions,
    sessions: usize,
    away: bool,
    unlocked_during_visit: bool,
    lock_at: Option<Instant>,
    restore_at: Option<Instant>,
    pub darkened: bool,
    last_state: Option<LockState>,
}
impl Privacy {
    pub fn joined(&mut self, away: bool) {
        if self.sessions == 0 {
            self.unlocked_during_visit = false;
        }
        self.sessions += 1;
        self.away |= away;
        self.lock_at = None;
        self.restore_at = None;
        self.darkened |= self.options.darken && (away || !self.options.darken_away_only);
    }
    pub fn handoff(&mut self, away: bool, now: Instant) {
        self.joined(away);
        self.left(false, now);
    }
    pub fn left(&mut self, dropped: bool, now: Instant) {
        if self.sessions == 0 {
            return;
        }
        self.sessions -= 1;
        if self.sessions != 0 {
            return;
        }
        if !self.unlocked_during_visit
            && self.options.lock
            && (!self.options.lock_away_only || self.away)
        {
            self.lock_at = Some(
                now + Duration::from_secs(if dropped {
                    self.options.lock_delay.max(30)
                } else {
                    self.options.lock_delay
                }),
            );
        }
        if self.darkened {
            self.restore_at = Some(
                now + Duration::from_secs(if dropped {
                    self.options.darken_delay.max(30)
                } else {
                    self.options.darken_delay
                }),
            );
        }
        self.away = false;
    }
    pub fn tick(&mut self, now: Instant, locked: bool, local_input: bool) -> bool {
        self.tick_state(
            now,
            if locked {
                LockState::Locked
            } else {
                LockState::Unlocked
            },
            local_input,
        )
    }
    pub fn tick_state(&mut self, now: Instant, state: LockState, local_input: bool) -> bool {
        let locked = state != LockState::Unlocked;
        if self.last_state == Some(LockState::Locked) && !locked {
            self.unlocked_during_visit = self.sessions > 0;
            self.darkened = false;
            self.lock_at = None;
            self.restore_at = None;
        }
        self.last_state = Some(state);
        let lock = self.lock_at.is_some_and(|d| now >= d);
        if lock {
            self.lock_at = None;
        }
        let local_lock = self.darkened && local_input && self.sessions > 0;
        if self.restore_at.is_some_and(|d| local_input || now >= d) {
            self.darkened = false;
            self.restore_at = None;
        }
        !locked && (lock || local_lock)
    }
}
