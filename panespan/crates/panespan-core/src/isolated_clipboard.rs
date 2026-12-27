use std::sync::{Arc, Weak};

pub const MAX_TEXT_BYTES: usize = 256 * 1024;
#[derive(Clone, Debug)]
pub struct Permit {
    namespace: Weak<()>,
    epoch: u64,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    Disabled,
    WrongNamespace,
    Stale,
    InvalidText,
    InvalidImage,
    Exhausted,
}

#[derive(Default)]
pub struct IsolatedClipboard {
    namespace: Arc<()>,
    epoch: u64,
    enabled: bool,
    locked: bool,
    exhausted: bool,
    text: Option<String>,
    image: Option<Vec<u8>>,
}
impl IsolatedClipboard {
    pub fn new() -> Self {
        Self::default()
    }
    fn invalidate(&mut self) {
        self.enabled = false;
        self.text = None;
        self.image = None;
        match self.epoch.checked_add(1) {
            Some(next) => self.epoch = next,
            None => self.exhausted = true,
        }
    }

    pub fn opt_in(&mut self) -> Result<Permit, Refusal> {
        if self.locked {
            return Err(Refusal::Disabled);
        }
        self.invalidate();
        if self.exhausted {
            return Err(Refusal::Exhausted);
        }
        self.enabled = true;
        Ok(Permit {
            namespace: Arc::downgrade(&self.namespace),
            epoch: self.epoch,
        })
    }
    pub fn revoke(&mut self) {
        self.invalidate();
    }

    pub fn set_locked(&mut self, locked: bool) {
        if locked {
            self.invalidate();
        }
        self.locked = locked;
    }
    pub(crate) fn check(&self, permit: &Permit) -> Result<(), Refusal> {
        if !Weak::ptr_eq(&permit.namespace, &Arc::downgrade(&self.namespace)) {
            return Err(Refusal::WrongNamespace);
        }
        if self.exhausted {
            return Err(Refusal::Exhausted);
        }
        if self.locked || !self.enabled {
            return Err(Refusal::Disabled);
        }
        if permit.epoch != self.epoch {
            return Err(Refusal::Stale);
        }
        Ok(())
    }
    pub fn write(&mut self, permit: &Permit, text: &str) -> Result<(), Refusal> {
        self.check(permit)?;
        if text.is_empty() || text.len() > MAX_TEXT_BYTES || text.contains('\0') {
            return Err(Refusal::InvalidText);
        }
        self.image = None;
        self.text = Some(text.to_owned());
        Ok(())
    }
    pub fn write_image(
        &mut self,
        permit: &Permit,
        image: Vec<u8>,
        _away: bool,
    ) -> Result<(), Refusal> {
        self.check(permit)?;
        use crate::messages::Clipboard;
        if image.len() > Clipboard::MAX_IMAGE_BYTES || Clipboard::image_type(&image).is_none() {
            return Err(Refusal::InvalidImage);
        }
        self.text = None;
        self.image = Some(image);
        Ok(())
    }
    pub fn image(&self, permit: &Permit) -> Option<&[u8]> {
        self.check(permit).ok()?;
        self.image.as_deref()
    }
    pub fn read(&self, permit: &Permit) -> Result<Option<String>, Refusal> {
        self.check(permit)?;
        Ok(self.text.clone())
    }
}
