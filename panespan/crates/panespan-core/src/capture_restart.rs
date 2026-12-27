use std::time::{Duration, Instant};

#[derive(Default, Debug)]
pub struct CaptureRestart {
    attempts: usize,
    running_since: Option<Instant>,
    deadline: Option<Instant>,
}

impl CaptureRestart {
    const DELAYS_MS: [u64; 6] = [250, 1000, 2000, 4000, 8000, 15000];

    pub fn started(&mut self, now: Instant) {
        self.deadline = None;
        self.running_since = Some(now);
    }

    pub fn stopped(&mut self, now: Instant) -> Option<Duration> {
        if self
            .running_since
            .take()
            .is_some_and(|start| now.duration_since(start) >= Duration::from_secs(10))
        {
            self.attempts = 0;
        }
        let delay = Duration::from_millis(*Self::DELAYS_MS.get(self.attempts)?);
        self.deadline = Some(now + delay);
        Some(delay)
    }

    pub fn take_due(&mut self, now: Instant) -> bool {
        if self.deadline.is_some_and(|when| now >= when) {
            self.deadline = None;
            self.attempts += 1;
            return true;
        }
        false
    }
}
