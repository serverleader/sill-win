#![allow(dead_code)]

use super::audio::{PcmBlock, SourceId, MAX_FRAMES};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
};
const UNITS: u64 = 10_000_000;
const RATE: u64 = 48_000;
const MAX_AGE: u64 = 2_000_000;
#[derive(Debug, PartialEq, Eq)]
pub enum TimeError {
    Clock,
    Overflow,
    Source,
    Exhausted,
    Packet,
}
#[derive(Clone, Copy, Debug)]
pub struct ClockSample {
    pub qpc_100ns: u64,
    pub unix_100ns: u64,
}
impl ClockSample {
    pub fn bracket(
        before: i64,
        after: i64,
        frequency: i64,
        unix_100ns: u64,
    ) -> Result<Self, TimeError> {
        if before < 0 || after < before || frequency <= 0 {
            return Err(TimeError::Clock);
        }
        let ticks = before as u128 + (after - before) as u128 / 2;
        let convert = |v: u128| {
            u64::try_from(v * UNITS as u128 / frequency as u128).map_err(|_| TimeError::Overflow)
        };
        if convert((after - before) as u128)? > 100_000 {
            return Err(TimeError::Clock);
        }
        Ok(Self {
            qpc_100ns: convert(ticks)?,
            unix_100ns,
        })
    }
    fn unix_at(&self, qpc: u64) -> Result<u64, TimeError> {
        u64::try_from(self.unix_100ns as i128 + qpc as i128 - self.qpc_100ns as i128)
            .map_err(|_| TimeError::Overflow)
    }
}
#[derive(Default)]
pub struct Epochs(AtomicU32);
impl Epochs {
    fn next(&self) -> Result<u16, TimeError> {
        self.0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n <= u16::MAX as u32).then(|| n + 1)
            })
            .map(|n| n as u16)
            .map_err(|_| TimeError::Exhausted)
    }
}
#[derive(Debug)]
pub struct Stamp {
    pub epoch: u16,
    pub reset_encoder: bool,
    pub first_sample_seconds: f64,
}
impl Stamp {
    pub fn time_at_frame(&self, offset: i64) -> Result<f64, TimeError> {
        let time = self.first_sample_seconds + offset as f64 / RATE as f64;
        precise_seconds(time)
    }
}
fn precise_seconds(t: f64) -> Result<f64, TimeError> {
    if !t.is_finite() || t < 0.0 || t + 1.0 / RATE as f64 == t {
        Err(TimeError::Overflow)
    } else {
        Ok(t)
    }
}
pub struct Timeline {
    source: SourceId,
    epochs: Arc<Epochs>,
    anchor: Option<ClockSample>,
    epoch: Option<u16>,
    last_qpc: Option<u64>,
    next_position: Option<u64>,
    next_qpc: Option<u64>,
    observed: Option<u64>,
}
impl Timeline {
    pub fn new(source: SourceId, epochs: Arc<Epochs>) -> Self {
        Self {
            source,
            epochs,
            anchor: None,
            epoch: None,
            last_qpc: None,
            next_position: None,
            next_qpc: None,
            observed: None,
        }
    }

    pub fn accept(
        &mut self,
        source: &SourceId,
        packet: &PcmBlock,
        clock: ClockSample,
    ) -> Result<Option<Stamp>, TimeError> {
        if !self.source.same(source) {
            return Err(TimeError::Source);
        }
        if packet.frames == 0
            || packet.frames > MAX_FRAMES
            || packet.bytes.len() != packet.frames as usize * 4
        {
            return Err(TimeError::Packet);
        }
        if packet.qpc_100ns > clock.qpc_100ns
            || self.observed.is_some_and(|old| clock.qpc_100ns < old)
        {
            return Err(TimeError::Clock);
        }
        let anchor = self.anchor.unwrap_or(clock);

        if anchor.unix_at(clock.qpc_100ns)?.abs_diff(clock.unix_100ns) > 500_000 {
            return Err(TimeError::Clock);
        }

        self.observed = Some(clock.qpc_100ns);
        if clock.qpc_100ns - packet.qpc_100ns > MAX_AGE
            || self.last_qpc.is_some_and(|old| packet.qpc_100ns <= old)
        {
            return Ok(None);
        }
        if !packet.discontinuity
            && self
                .next_position
                .is_some_and(|next| packet.device_position < next)
        {
            return Ok(None);
        }
        let unix = anchor.unix_at(packet.qpc_100ns)?;
        let seconds = precise_seconds(unix as f64 / UNITS as f64)?;
        let next_position = packet
            .device_position
            .checked_add(packet.frames as u64)
            .ok_or(TimeError::Overflow)?;
        let duration = packet.frames as u64 * UNITS / RATE;
        let next_qpc = packet
            .qpc_100ns
            .checked_add(duration)
            .ok_or(TimeError::Overflow)?;

        let reset = self.epoch.is_none()
            || packet.discontinuity
            || self
                .next_position
                .is_some_and(|p| p != packet.device_position)
            || self
                .next_qpc
                .is_some_and(|q| q.abs_diff(packet.qpc_100ns) > duration / 4);
        let epoch = if reset {
            self.epochs.next()?
        } else {
            self.epoch.unwrap()
        };
        self.anchor = Some(anchor);
        self.epoch = Some(epoch);
        self.last_qpc = Some(packet.qpc_100ns);
        self.next_position = Some(next_position);
        self.next_qpc = Some(next_qpc);
        self.observed = Some(clock.qpc_100ns);
        Ok(Some(Stamp {
            epoch,
            reset_encoder: reset,
            first_sample_seconds: seconds,
        }))
    }
}
