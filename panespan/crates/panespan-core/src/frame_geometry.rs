use std::time::{Duration, Instant};

pub const MIN_REBUILD_INTERVAL: Duration = Duration::from_millis(100);

pub const MAX_SIDE: i32 = 16384;

pub const MIN_SIDE: i32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub width: i32,
    pub height: i32,
    pub dpi: u32,
}

impl Geometry {
    fn valid(self) -> bool {
        (MIN_SIDE..=MAX_SIDE).contains(&self.width)
            && (MIN_SIDE..=MAX_SIDE).contains(&self.height)
            && (48..=768).contains(&self.dpi)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowPresence {
    Shown,

    Minimized,

    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameDecision {
    Encode,

    Rebuild(Geometry),

    Drop,

    Hold,

    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleDecision {
    Wait,

    AnswerKeyframeFromLast,

    Rebuild(Geometry),

    Stop,
}

#[derive(Debug)]
pub struct FrameGeometry {
    current: Geometry,
    monitor: bool,
    last_rebuild: Option<Instant>,
    pending: Option<Geometry>,
    minimized: bool,
    resumed: bool,
    rebuilds: u32,
}

impl FrameGeometry {
    pub fn new(current: Geometry, monitor: bool) -> Option<Self> {
        current.valid().then_some(Self {
            current,
            monitor,
            last_rebuild: None,
            pending: None,
            minimized: false,
            resumed: false,
            rebuilds: 0,
        })
    }

    pub fn current(&self) -> Geometry {
        self.current
    }

    pub fn minimized(&self) -> bool {
        self.minimized
    }

    pub fn rebuilds(&self) -> u32 {
        self.rebuilds
    }

    pub fn take_resumed(&mut self) -> bool {
        std::mem::take(&mut self.resumed)
    }

    fn presence(&mut self, presence: WindowPresence) -> Option<bool> {
        match presence {
            WindowPresence::Gone => None,
            WindowPresence::Minimized if self.monitor => None,
            WindowPresence::Minimized => {
                self.minimized = true;

                self.pending = None;
                Some(false)
            }
            WindowPresence::Shown => {
                if self.minimized {
                    self.minimized = false;
                    self.resumed = true;
                }
                Some(true)
            }
        }
    }

    fn rebuild_due(&self, now: Instant) -> bool {
        self.last_rebuild
            .is_none_or(|at| now.saturating_duration_since(at) >= MIN_REBUILD_INTERVAL)
    }

    pub fn on_frame(
        &mut self,
        presence: WindowPresence,
        observed: Geometry,
        now: Instant,
    ) -> FrameDecision {
        match self.presence(presence) {
            None => return FrameDecision::Stop,
            Some(false) => return FrameDecision::Hold,
            Some(true) => {}
        }
        if observed == self.current {
            self.pending = None;
            return FrameDecision::Encode;
        }
        if self.monitor {
            return FrameDecision::Stop;
        }
        if !observed.valid() {
            return if observed.width > MAX_SIDE || observed.height > MAX_SIDE {
                FrameDecision::Stop
            } else {
                FrameDecision::Drop
            };
        }
        if self.rebuild_due(now) {
            FrameDecision::Rebuild(observed)
        } else {
            self.pending = Some(observed);
            FrameDecision::Drop
        }
    }

    pub fn on_idle(
        &mut self,
        presence: WindowPresence,
        keyframe_requested: bool,
        has_last: bool,
        now: Instant,
    ) -> IdleDecision {
        if self.presence(presence).is_none() {
            return IdleDecision::Stop;
        }
        if !self.minimized {
            if let Some(pending) = self.pending {
                if self.rebuild_due(now) {
                    return IdleDecision::Rebuild(pending);
                }
            }
        }
        if keyframe_requested && has_last {
            IdleDecision::AnswerKeyframeFromLast
        } else {
            IdleDecision::Wait
        }
    }

    pub fn rebuilt(&mut self, geometry: Geometry, now: Instant) {
        self.current = geometry;
        self.pending = None;
        self.last_rebuild = Some(now);
        self.rebuilds = self.rebuilds.saturating_add(1);
    }
}

pub fn points_dpi(monitor_effective: Option<(u32, u32)>) -> Option<u32> {
    let (x, y) = monitor_effective?;

    (x == y && (48..=768).contains(&x)).then_some(x)
}
