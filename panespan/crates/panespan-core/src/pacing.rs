use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct HomePacing {
    frames: VecDeque<(usize, bool, Instant)>,
    bytes: usize,
    drain_since: Option<Instant>,
    over_ceiling: bool,
    key_bytes: usize,
    other_bytes: usize,
    floor: usize,
    key_taken: Option<Instant>,
    started: bool,
    lost: Option<Instant>,
    waiting: bool,
    one_off: bool,
    quick_repeat: bool,
}

#[derive(Default)]
pub struct RecoveryRequests {
    last_request: Option<Instant>,
    last_keyframe: Option<Instant>,
}

impl RecoveryRequests {
    pub fn keyframe(&mut self, now: Instant) {
        self.last_keyframe = Some(now);
    }

    fn due(&self, now: Instant, quick: bool, beside_calm: bool, other_key_in_flight: bool) -> bool {
        let recent = |t: Option<Instant>, ms| {
            t.is_some_and(|t| now.duration_since(t) < Duration::from_millis(ms))
        };
        if recent(self.last_request, 250)
            || (other_key_in_flight && recent(self.last_keyframe, 4000))
        {
            return false;
        }
        quick
            || if beside_calm {
                !recent(self.last_request, 4000) && !recent(self.last_keyframe, 4000)
            } else {
                !recent(self.last_request, 2000)
            }
    }
}
impl HomePacing {
    pub fn admit(&mut self, key: bool, parameters: bool, bytes: usize, now: Instant) -> bool {
        let pending = self.bytes.saturating_add(self.other_bytes);
        let recovering = self.waiting || !self.started;
        let late = self.frames.front().is_some_and(|&(_, _, t)| {
            now.duration_since(self.key_taken.map_or(t, |k| k.max(t))) > Duration::from_secs(1)
        });
        let backed_up = if recovering {
            !key || !parameters
                || (self.started && (!self.frames.is_empty() || pending > 256 * 1024))
        } else if self.key_bytes == 0 && late {
            true
        } else if key {
            !parameters || self.key_bytes > 0 || self.frames.len() > 2 || pending > 256 * 1024
        } else if self.key_bytes > 0 {
            pending - self.key_bytes > 512 * 1024
        } else {
            self.frames.len() + usize::from(self.other_bytes != 0) > 2
                && (self.floor == 0 || pending > self.floor + 128 * 1024)
        };
        if !backed_up && bytes.saturating_add(pending) > 64 << 20 {
            self.over_ceiling = true;
        }
        if backed_up || self.over_ceiling {
            if self.started {
                if !self.waiting
                    && self
                        .lost
                        .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2))
                {
                    self.one_off = true;
                    self.quick_repeat = true;
                }
                self.lost = Some(now);
            }
            self.waiting = true;
            return false;
        }
        if recovering {
            self.one_off = false;
        }
        self.started = true;
        self.waiting = false;
        self.drain_since.get_or_insert(now);
        self.frames.push_back((bytes, key, now));
        self.bytes += bytes;
        if key {
            self.key_bytes += bytes;
        }
        true
    }

    pub fn other_message(&mut self, bytes: usize) {
        self.other_bytes = bytes;
        let pending = self.bytes.saturating_add(bytes);
        self.floor = self.floor.min(pending);
        self.over_ceiling |= pending > 64 << 20;
    }
    pub fn taken(&mut self, now: Instant) {
        if let Some((bytes, key, _)) = self.frames.pop_front() {
            self.drain_since = (!self.frames.is_empty()).then_some(now);
            self.bytes -= bytes;
            if key {
                self.key_bytes -= bytes;
                self.key_taken = Some(now);
                self.floor = self.bytes + self.other_bytes;
            }
            self.floor = self.floor.min(self.bytes + self.other_bytes);
        }
    }
    pub fn clipboard_ready(&self, extra_bytes: usize) -> bool {
        self.key_bytes == 0
            && self
                .bytes
                .saturating_add(self.other_bytes)
                .saturating_add(extra_bytes)
                <= 64 * 1024
    }
    pub fn should_disconnect(&self, connected: Instant, now: Instant) -> bool {
        self.over_ceiling
            || backlog_expired(
                false,
                now.duration_since(connected),
                self.drain_since.map(|t| now.duration_since(t)),
                self.frames
                    .front()
                    .map_or(Duration::ZERO, |f| now.duration_since(f.2)),
            )
    }

    pub fn defer_for_host_wait(&mut self, waited: Duration, now: Instant) {
        if let Some(since) = self.drain_since.as_mut() {
            *since = (*since + waited).min(now);
        }
        for (_, _, at) in &mut self.frames {
            *at = (*at + waited).min(now);
        }
    }

    pub fn request_due(
        &mut self,
        now: Instant,
        requests: &mut RecoveryRequests,
        beside_calm: bool,
        other_key_in_flight: bool,
    ) -> bool {
        if self.started
            && self.waiting
            && self.frames.is_empty()
            && self.other_bytes <= 32 * 1024
            && requests.due(
                now,
                self.one_off || self.quick_repeat,
                beside_calm,
                other_key_in_flight,
            )
        {
            requests.last_request = Some(now);
            if self.one_off {
                self.one_off = false;
            } else {
                self.quick_repeat = false;
            }
            true
        } else {
            false
        }
    }
}
pub const AWAY_FRAME_CEILING: Duration = Duration::from_secs(30);

pub fn backlog_expired(
    away: bool,
    connected_for: Duration,
    no_progress: Option<Duration>,
    oldest: Duration,
) -> bool {
    let (grace, drain, ceiling) = if away {
        (15, 15, AWAY_FRAME_CEILING)
    } else {
        (8, 4, Duration::from_secs(10))
    };
    connected_for > Duration::from_secs(grace)
        && (no_progress.is_some_and(|d| d > Duration::from_secs(drain)) || oldest > ceiling)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CatalogItem {
    Icon(String),

    Thumbnail(u32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CatalogLink {
    pub keyframe_busy: bool,

    pub waiting: usize,

    pub reached: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct CatalogHold {
    messages: HashMap<CatalogItem, Vec<u8>>,
    icons: VecDeque<String>,
    thumbnails: VecDeque<u32>,
    shown_apps: HashSet<String>,
    icons_turn: bool,
    icons_gone: usize,
    thumbnails_gone: usize,
    awaits_picture: bool,
    window: f64,
    growing: bool,

    on_the_way: VecDeque<(usize, f64, bool)>,
    at_once: bool,

    unjudged: usize,
    unjudged_since: f64,
    times: VecDeque<f64>,
    trips: VecDeque<f64>,
    late: bool,
    rest_until: f64,
    cut_until: f64,
    began: f64,
    picture_since: f64,
    waiting_since: f64,
}

impl CatalogHold {
    pub const LOOK: f64 = 0.05;
    pub const PICTURE_WAIT: f64 = 3.0;
    pub const IDLE_BYTES: usize = 16 * 1024;
    pub const STRIP_AT_ONCE: usize = 16;
    pub const MOST_AT_ONCE: usize = 32;
    pub const SLACK: f64 = 0.2;
    pub const LATE_BY: f64 = 0.25;
    pub const REMEMBERED: usize = 8;
    pub const REPORTS_REMEMBERED: usize = 20;
    pub const MOST_WAIT: f64 = 3.0;
    pub const MOST_WAIT_LISTED: f64 = 1.0;
    pub const REPORT_AFTER: f64 = 0.5;
    pub const REPORTS_WITHIN: f64 = 5.0;

    pub fn wire_bytes(framed_len: usize) -> usize {
        framed_len + 22 * (framed_len / 16_384 + 1)
    }

    pub fn new(now: f64) -> Self {
        Self {
            messages: HashMap::new(),
            icons: VecDeque::new(),
            thumbnails: VecDeque::new(),
            shown_apps: HashSet::new(),
            icons_turn: false,
            icons_gone: 0,
            thumbnails_gone: 0,
            awaits_picture: true,
            window: 1.0,
            growing: true,
            on_the_way: VecDeque::new(),
            at_once: false,
            unjudged: 0,
            unjudged_since: 0.0,
            times: VecDeque::new(),
            trips: VecDeque::new(),
            late: false,
            rest_until: f64::NEG_INFINITY,
            cut_until: f64::NEG_INFINITY,
            began: now,
            picture_since: now,
            waiting_since: now,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn awaits_picture(&self) -> bool {
        self.awaits_picture
    }

    pub fn late(&self) -> bool {
        self.late
    }

    pub fn window(&self) -> f64 {
        self.window
    }

    pub fn unjudged(&self) -> usize {
        self.unjudged
    }

    pub fn on_the_way(&self) -> usize {
        self.on_the_way.len()
    }

    pub fn icons_gone(&self) -> usize {
        self.icons_gone
    }

    pub fn thumbnails_gone(&self) -> usize {
        self.thumbnails_gone
    }

    pub fn hold(&mut self, item: CatalogItem, payload: Vec<u8>, now: f64) {
        if self.messages.is_empty() {
            self.waiting_since = now;
        }
        if self.messages.insert(item.clone(), payload).is_some() {
            return;
        }
        match item {
            CatalogItem::Icon(app) => self.icons.push_back(app),
            CatalogItem::Thumbnail(id) => self.thumbnails.push_back(id),
        }
    }

    pub fn listed<'a>(&mut self, windows: impl IntoIterator<Item = (u32, &'a str)>) {
        self.shown_apps.clear();
        let mut there = HashSet::new();
        for (id, app) in windows {
            there.insert(id);
            if !app.is_empty() {
                self.shown_apps.insert(app.to_string());
            }
        }
        self.thumbnails.retain(|id| {
            let keep = there.contains(id);
            if !keep {
                self.messages.remove(&CatalogItem::Thumbnail(*id));
            }
            keep
        });
    }

    pub fn picture_due(&mut self, now: f64) {
        self.awaits_picture = true;
        self.picture_since = now;
    }

    pub fn picture_sent(&mut self) {
        self.awaits_picture = false;
    }

    fn quickest(&self) -> Option<f64> {
        let mut min = f64::INFINITY;
        for &v in self.times.iter().chain(self.trips.iter()) {
            if v < min {
                min = v;
            }
        }
        min.is_finite().then_some(min)
    }

    fn note(&mut self, reached: Option<usize>, now: f64) {
        let limit = reached.unwrap_or(usize::MAX);
        while let Some(&(end, went, tells)) = self.on_the_way.front() {
            if end > limit {
                break;
            }
            self.on_the_way.pop_front();
            if !tells {
                continue;
            }
            let took = (now - went).max(0.0);
            let lowest_trip = self.trips.iter().copied().fold(f64::INFINITY, f64::min);
            let half_trip = if lowest_trip.is_finite() {
                lowest_trip / 2.0
            } else {
                0.0
            };

            if reached.is_none() || took < half_trip {
                self.unjudged += 1;
                self.unjudged_since = self.unjudged_since.max(went);
                continue;
            }
            self.times.push_back(took);
            while self.times.len() > Self::REMEMBERED {
                self.times.pop_front();
            }
            let over = took - self.quickest().unwrap_or(took);
            if over <= Self::SLACK {
                let step = if self.growing { 1.0 } else { 0.5 };
                self.window = (self.window + step).min(Self::MOST_AT_ONCE as f64);
            } else {
                self.cut(now);
                self.rest_until = self.rest_until.max(now + over);
            }
        }
    }

    fn cut(&mut self, now: f64) {
        if now < self.cut_until {
            return;
        }
        self.window = (self.window / 2.0).max(1.0);
        self.growing = false;
        self.cut_until = now + self.quickest().unwrap_or(0.0) + Self::LOOK;
    }

    pub fn reported(&mut self, rtt_ms: i64, now: f64) {
        let trip = rtt_ms as f64 / 1000.0;
        if rtt_ms >= 0 {
            self.trips.push_back(trip);
            while self.trips.len() > Self::REPORTS_REMEMBERED {
                self.trips.pop_front();
            }
        }
        let lowest = self.trips.iter().copied().fold(f64::INFINITY, f64::min);
        let lowest = if lowest.is_finite() { lowest } else { 0.0 };
        if rtt_ms < 0 || trip > lowest + Self::LATE_BY {
            if !self.late {
                self.cut(now);
            }
            self.late = true;
            return;
        }
        if self.late {
            self.late = false;
            self.unjudged = 0;
            return;
        }
        if self.unjudged > 0 && now - self.unjudged_since >= Self::REPORT_AFTER + lowest {
            self.unjudged = 0;
            self.window = (self.window * 2.0).min(Self::MOST_AT_ONCE as f64);
        }
    }

    pub fn ready(&mut self, link: CatalogLink, now: f64) -> usize {
        self.note(link.reached, now);
        self.at_once = false;
        if self.is_empty() {
            return 0;
        }
        if self.awaits_picture && now - self.picture_since < Self::PICTURE_WAIT {
            return 0;
        }
        let strip = self
            .icons
            .iter()
            .filter(|app| self.shown_apps.contains(app.as_str()))
            .count();
        let idle = !link.keyframe_busy && link.waiting <= Self::IDLE_BYTES;
        if idle && strip > 0 && self.icons_gone < Self::STRIP_AT_ONCE {
            self.at_once = true;
            return strip.min(Self::STRIP_AT_ONCE - self.icons_gone);
        }
        let max_wait = if strip > 0 {
            Self::MOST_WAIT_LISTED
        } else {
            Self::MOST_WAIT
        };
        if now - self.waiting_since >= max_wait {
            return 1;
        }
        if !idle || self.late || now < self.rest_until {
            return 0;
        }
        if self.trips.is_empty() && now - self.began < Self::REPORTS_WITHIN {
            return 0;
        }
        let room =
            (self.window as isize) - (self.on_the_way.len() as isize) - (self.unjudged as isize);
        if room <= 0 {
            return 0;
        }
        let share = match self.quickest() {
            Some(q) => (self.window * Self::LOOK / q.max(Self::LOOK))
                .ceil()
                .max(1.0) as usize,
            None => 1,
        };
        (room as usize).min(share).min(self.len())
    }

    pub fn went(&mut self, end: usize, now: f64) {
        self.on_the_way.push_back((end, now, !self.at_once));
        self.waiting_since = now;
    }

    pub fn next(&mut self) -> Option<(CatalogItem, Vec<u8>)> {
        if let Some(pos) = self
            .icons
            .iter()
            .position(|app| self.shown_apps.contains(app.as_str()))
        {
            return self.take_icon(pos);
        }
        if !self.thumbnails.is_empty() && (self.icons.is_empty() || !self.icons_turn) {
            let id = self.thumbnails.pop_front()?;
            self.icons_turn = true;
            self.thumbnails_gone += 1;
            let key = CatalogItem::Thumbnail(id);
            let payload = self.messages.remove(&key)?;
            return Some((key, payload));
        }
        if !self.icons.is_empty() {
            return self.take_icon(0);
        }
        None
    }

    fn take_icon(&mut self, index: usize) -> Option<(CatalogItem, Vec<u8>)> {
        let app = self.icons.remove(index)?;
        self.icons_turn = false;
        self.icons_gone += 1;
        let key = CatalogItem::Icon(app);
        let payload = self.messages.remove(&key)?;
        Some((key, payload))
    }

    pub fn drop_all(&mut self) -> bool {
        let had_icons = !self.icons.is_empty();
        self.messages.clear();
        self.icons.clear();
        self.thumbnails.clear();
        had_icons
    }
}
