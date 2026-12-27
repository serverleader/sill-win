use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const MAX_TEXT: usize = 262_144;
pub const MAX_PAYLOAD: usize = 1_048_576;
pub const CLIPBOARD_KIND: u8 = 32;
pub const AUDIO_KIND: u8 = 43;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Oversize,
    Invalid,
    Disabled,
    RateLimited,
    QueueFull,
}

#[derive(Default, Serialize, Deserialize)]
struct Clipboard {
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<bool>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum ClipboardAction {
    Subscribe,
    Stop,
    Text(String),
}

pub fn decode_clipboard(payload: &[u8]) -> Result<ClipboardAction, Error> {
    if payload.len() > MAX_PAYLOAD {
        return Err(Error::Oversize);
    }
    let c: Clipboard = serde_json::from_slice(payload).map_err(|_| Error::Invalid)?;
    if c.stop == Some(true) {
        return Ok(ClipboardAction::Stop);
    }
    match c.text {
        Some(t) if t.len() > MAX_TEXT => Err(Error::Oversize),
        Some(t) if !t.is_empty() => Ok(ClipboardAction::Text(t)),
        _ => Ok(ClipboardAction::Subscribe),
    }
}
pub fn encode_clipboard(text: &str) -> Result<Vec<u8>, Error> {
    if text.is_empty() {
        return Err(Error::Invalid);
    }
    if text.len() > MAX_TEXT {
        return Err(Error::Oversize);
    }
    let bytes = serde_json::to_vec(&Clipboard {
        text: Some(text.into()),
        stop: None,
    })
    .map_err(|_| Error::Invalid)?;
    if bytes.len() > MAX_PAYLOAD {
        return Err(Error::Oversize);
    }
    Ok(bytes)
}

pub fn choose_codec<'a>(offered: &'a [String], makes: &[&str]) -> Option<&'a str> {
    offered
        .iter()
        .find(|c| makes.contains(&c.as_str()))
        .map(String::as_str)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioDecision {
    Disabled,
    UnrelatedProcess,
    HostProcess,
    BackendUnverified,
}

pub fn audio_decision(opted_in: bool, selected: u32, source: u32, host: u32) -> AudioDecision {
    if !opted_in {
        AudioDecision::Disabled
    } else if source == host {
        AudioDecision::HostProcess
    } else if source != selected {
        AudioDecision::UnrelatedProcess
    } else {
        AudioDecision::BackendUnverified
    }
}

#[derive(Default)]
pub struct Device {
    opted_in: bool,
    locked: bool,
    subscribed: bool,
    arrivals: VecDeque<std::time::Instant>,
    pending: VecDeque<(bool, Vec<u8>)>,
}
impl Device {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn opt_in(&mut self) {
        if !self.locked {
            self.opted_in = true;
        }
    }

    pub fn revoke(&mut self) {
        self.opted_in = false;
        self.stop_subscription();
    }

    pub fn stop_subscription(&mut self) {
        self.subscribed = false;
        self.pending.clear();
        self.arrivals.clear();
    }

    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
        if locked {
            self.revoke();
        }
    }
    pub fn receive(
        &mut self,
        payload: &[u8],
        now: std::time::Instant,
    ) -> Result<ClipboardAction, Error> {
        self.receive_action(decode_clipboard(payload)?, now)
    }
    pub fn receive_action(
        &mut self,
        action: ClipboardAction,
        now: std::time::Instant,
    ) -> Result<ClipboardAction, Error> {
        if action == ClipboardAction::Stop {
            self.stop_subscription();
            return Ok(action);
        }
        if self.locked || !self.opted_in {
            return Err(Error::Disabled);
        }

        if self.arrivals.back().is_some_and(|last| now < *last) {
            return Err(Error::Invalid);
        }
        while self
            .arrivals
            .front()
            .is_some_and(|t| now.duration_since(*t).as_secs() >= 1)
        {
            self.arrivals.pop_front();
        }
        if self.arrivals.len() == 4 {
            return Err(Error::RateLimited);
        }
        self.arrivals.push_back(now);
        self.subscribed = true;
        Ok(action)
    }

    pub fn can_send(&self) -> bool {
        self.opted_in && !self.locked && self.subscribed
    }
    pub fn enqueue(&mut self, text: &str) -> Result<(), Error> {
        self.enqueue_payload(false, encode_clipboard(text)?)
    }
    pub fn drop_images(&mut self) {
        self.pending.retain(|(image, _)| !image);
    }
    pub fn enqueue_payload(&mut self, image: bool, payload: Vec<u8>) -> Result<(), Error> {
        if !self.can_send() {
            return Err(Error::Disabled);
        }
        if self.pending.len() >= 2 {
            return Err(Error::QueueFull);
        }
        self.pending.push_back((image, payload));
        Ok(())
    }

    pub fn subscribed(&self) -> bool {
        self.opted_in && !self.locked && self.subscribed
    }
    pub fn take_pending(&mut self) -> Option<Vec<u8>> {
        self.take_pending_content().map(|(_, bytes)| bytes)
    }
    pub fn next_is_image(&self) -> bool {
        self.pending.front().is_some_and(|(image, _)| *image)
    }
    pub fn take_pending_content(&mut self) -> Option<(bool, Vec<u8>)> {
        if !self.can_send() {
            return None;
        }
        self.pending.pop_front()
    }
}

pub fn peer_accepts_clipboard(generation: Option<u32>) -> bool {
    generation.is_some_and(|g| g >= 1)
}
