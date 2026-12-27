#![allow(dead_code)]
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

pub const MAX_FRAMES: u32 = 4800;

pub fn supported_os(major: u32, build: u32) -> bool {
    major >= 10 && build >= 20348
}

pub fn packet_length(frames: u32, flags: u32) -> Result<usize, Error> {
    if frames == 0 || frames > MAX_FRAMES || flags & !3 != 0 {
        return Err(Error::Buffer);
    }
    Ok(frames as usize * 4)
}
pub fn copy_packet(frames: u32, flags: u32, data: Option<&[u8]>) -> Result<Vec<u8>, Error> {
    let length = packet_length(frames, flags)?;
    if flags & 2 != 0 {
        return Ok(vec![0; length]);
    }
    let data = data.ok_or(Error::Buffer)?;
    if data.len() != length {
        return Err(Error::Buffer);
    }
    Ok(data.to_vec())
}
#[derive(Debug, Clone)]
pub struct SourceId {
    pub pid: u32,
    pub created: u64,
    admission: Arc<()>,
}
impl SourceId {
    pub fn new(pid: u32, created: u64) -> Self {
        Self {
            pid,
            created,
            admission: Arc::new(()),
        }
    }
    pub fn same(&self, other: &Self) -> bool {
        self.pid == other.pid
            && self.created == other.created
            && Arc::ptr_eq(&self.admission, &other.admission)
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Disabled,
    WrongSource,
    TargetLost,
    UnsupportedOs,
    Activation,
    Timeout,
    Format,
    Buffer,
    Stopped,
    Clock,
}
#[derive(Debug)]
pub struct PcmBlock {
    pub bytes: Vec<u8>,
    pub frames: u32,
    pub device_position: u64,
    pub qpc_100ns: u64,
    pub discontinuity: bool,
}
impl PcmBlock {
    fn valid(&self) -> bool {
        self.frames > 0 && self.frames <= MAX_FRAMES && self.bytes.len() == self.frames as usize * 4
    }
}

pub struct StartPermit {
    source: SourceId,
    consent: Arc<AtomicBool>,
}
impl StartPermit {
    pub fn consent(&self) -> Arc<AtomicBool> {
        self.consent.clone()
    }
    pub fn permits(&self, source: &SourceId) -> bool {
        self.consent.load(Ordering::SeqCst) && self.source.same(source)
    }
}
pub trait Backend {
    fn clock(&self) -> Result<super::audio_time::ClockSample, Error> {
        Err(Error::Clock)
    }
    fn source(&self) -> SourceId;
    fn live(&self) -> bool;
    fn begin(&mut self, permit: &StartPermit) -> Result<(), Error>;
    fn ready(&self) -> bool;
    fn poll(&mut self) -> Result<Option<PcmBlock>, Error>;
    fn stop(&mut self);
}

pub struct Capture {
    consent: Arc<AtomicBool>,
    backend: Box<dyn Backend>,
    source: SourceId,
    active: bool,
    deadline: Instant,
}
impl Capture {
    pub fn start(
        backend: Box<dyn Backend>,
        selected: &SourceId,
        opted_in: bool,
        now: Instant,
    ) -> Result<Self, Error> {
        Self::start_with_consent(backend, selected, Arc::new(AtomicBool::new(opted_in)), now)
    }
    pub fn start_with_consent(
        mut backend: Box<dyn Backend>,
        selected: &SourceId,
        consent: Arc<AtomicBool>,
        now: Instant,
    ) -> Result<Self, Error> {
        let result = if !consent.load(Ordering::SeqCst) {
            Err(Error::Disabled)
        } else if !selected.same(&backend.source()) {
            Err(Error::WrongSource)
        } else if !backend.live() {
            Err(Error::TargetLost)
        } else {
            backend.begin(&StartPermit {
                source: selected.clone(),
                consent: consent.clone(),
            })
        };
        if let Err(e) = result {
            consent.store(false, Ordering::SeqCst);
            backend.stop();
            return Err(e);
        }
        let mut capture = Self {
            consent,
            backend,
            source: selected.clone(),
            active: true,
            deadline: now + Duration::from_secs(2),
        };
        if !capture.consent.load(Ordering::SeqCst) || !capture.backend.live() {
            capture.revoke();
            return Err(Error::TargetLost);
        }
        Ok(capture)
    }
    pub fn revoke(&mut self) {
        self.consent.store(false, Ordering::SeqCst);
        if self.active {
            self.active = false;
            self.backend.stop();
        }
    }
    pub fn selected(&mut self, selected: Option<&SourceId>) {
        if selected.is_none_or(|s| !s.same(&self.source)) {
            self.revoke();
        }
    }
    pub fn lock(&mut self) {
        self.revoke();
    }
    pub fn disconnect(&mut self) {
        self.revoke();
    }
    pub fn poll_timed(
        &mut self,
        now: Instant,
        timeline: &mut super::audio_time::Timeline,
    ) -> Result<Option<(PcmBlock, super::audio_time::Stamp)>, Error> {
        let Some(block) = self.poll(now)? else {
            return Ok(None);
        };
        let mapped = self.backend.clock().and_then(|clock| {
            timeline
                .accept(&self.source, &block, clock)
                .map_err(|_| Error::Clock)
        });
        if !self.consent.load(Ordering::SeqCst) || !self.backend.live() {
            self.revoke();
            return Err(Error::TargetLost);
        }
        match mapped {
            Ok(Some(stamp)) => Ok(Some((block, stamp))),
            Ok(None) => Ok(None),
            Err(e) => {
                self.revoke();
                Err(e)
            }
        }
    }
    pub fn poll(&mut self, now: Instant) -> Result<Option<PcmBlock>, Error> {
        if !self.active {
            return Err(Error::Stopped);
        }
        if !self.consent.load(Ordering::SeqCst) || !self.backend.live() {
            self.revoke();
            return Err(Error::TargetLost);
        }
        if !self.backend.ready() && now >= self.deadline {
            self.revoke();
            return Err(Error::Timeout);
        }
        let block = match self.backend.poll() {
            Ok(b) => b,
            Err(e) => {
                self.revoke();
                return Err(e);
            }
        };
        if !self.consent.load(Ordering::SeqCst) || !self.backend.live() {
            self.revoke();
            return Err(Error::TargetLost);
        }
        if block.as_ref().is_some_and(|b| !b.valid()) {
            self.revoke();
            return Err(Error::Buffer);
        }
        Ok(block)
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.revoke();
    }
}
