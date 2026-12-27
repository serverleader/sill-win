use crate::clipboard_adapter::policy::{audio_decision, choose_codec, AudioDecision};
use serde::Deserialize;
use std::sync::{Arc, Weak};

pub struct FixtureProcess {
    pid: u32,
    lifetime: Arc<()>,
}
impl FixtureProcess {
    pub fn new(pid: u32) -> Self {
        Self {
            pid,
            lifetime: Arc::new(()),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    Disabled,
    InvalidHello,
    NoCodec,
    WrongTarget,
    BackendUnverified,
}

#[derive(Debug)]
pub struct FixturePlan {
    codec: String,
    epoch: Weak<()>,
}
impl FixturePlan {
    pub fn codec(&self) -> &str {
        &self.codec
    }
}

pub struct FixtureAudioPolicy {
    host: u32,
    selected: Option<(u32, Weak<()>)>,
    offers: Vec<String>,
    consent: bool,
    locked: bool,
    connected: bool,
    epoch: Arc<()>,
}
impl FixtureAudioPolicy {
    pub fn new(host: u32) -> Self {
        Self {
            host,
            selected: None,
            offers: vec![],
            consent: false,
            locked: false,
            connected: true,
            epoch: Arc::new(()),
        }
    }
    pub fn revoke(&mut self) {
        self.consent = false;
        self.epoch = Arc::new(());
    }
    pub fn select(&mut self, process: Option<&FixtureProcess>) {
        self.revoke();
        self.selected = process.map(|p| (p.pid, Arc::downgrade(&p.lifetime)));
    }
    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
        if locked {
            self.revoke();
        }
    }
    pub fn disconnect(&mut self) {
        self.revoke();
        self.connected = false;
        self.selected = None;
        self.offers.clear();
    }

    pub fn hello(&mut self, bytes: &[u8]) -> Result<(), Refusal> {
        self.revoke();
        self.offers.clear();
        if !self.connected {
            return Err(Refusal::Disabled);
        }
        if bytes.len() > 16_384 {
            return Err(Refusal::InvalidHello);
        }
        #[derive(Deserialize)]
        struct Hello {
            audio: Option<Vec<String>>,
        }
        let hello: Hello = serde_json::from_slice(bytes).map_err(|_| Refusal::InvalidHello)?;
        let offers = hello.audio.unwrap_or_default();
        if offers.len() > 32 || offers.iter().any(|s| s.len() > 64) {
            return Err(Refusal::InvalidHello);
        }
        self.offers = offers;
        Ok(())
    }
    pub fn opt_in(&mut self) -> Result<(), Refusal> {
        self.revoke();
        if !self.connected || self.locked {
            return Err(Refusal::Disabled);
        }
        let Some((pid, life)) = &self.selected else {
            return Err(Refusal::WrongTarget);
        };
        if *pid == 0 || *pid == self.host || life.upgrade().is_none() {
            return Err(Refusal::WrongTarget);
        }
        self.consent = true;
        Ok(())
    }
    pub fn plan(&self, makes: &[&str]) -> Result<FixturePlan, Refusal> {
        if !self.consent || self.locked || !self.connected {
            return Err(Refusal::Disabled);
        }
        if self
            .selected
            .as_ref()
            .is_none_or(|(_, life)| life.upgrade().is_none())
        {
            return Err(Refusal::WrongTarget);
        }
        let codec = choose_codec(&self.offers, makes).ok_or(Refusal::NoCodec)?;
        Ok(FixturePlan {
            codec: codec.into(),
            epoch: Arc::downgrade(&self.epoch),
        })
    }
    pub fn check(&self, plan: &FixturePlan, source: &FixtureProcess) -> Result<(), Refusal> {
        if !self.consent
            || self.locked
            || !self.connected
            || !Weak::ptr_eq(&plan.epoch, &Arc::downgrade(&self.epoch))
        {
            return Err(Refusal::Disabled);
        }
        let Some((pid, life)) = &self.selected else {
            return Err(Refusal::WrongTarget);
        };
        if *pid != source.pid
            || source.pid == self.host
            || life.upgrade().is_none()
            || !Weak::ptr_eq(life, &Arc::downgrade(&source.lifetime))
        {
            return Err(Refusal::WrongTarget);
        }
        Ok(())
    }

    pub fn production_check(
        &self,
        plan: &FixturePlan,
        source: &FixtureProcess,
    ) -> Result<(), Refusal> {
        self.check(plan, source)?;
        debug_assert_eq!(
            audio_decision(true, source.pid, source.pid, self.host),
            AudioDecision::BackendUnverified
        );
        Err(Refusal::BackendUnverified)
    }
}
