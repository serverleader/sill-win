#[allow(dead_code)]
#[path = "../../../../components/panespan-sharing/src/lib.rs"]
pub(crate) mod policy;
use crate::isolated_clipboard::{IsolatedClipboard, Permit, Refusal};
use crate::messages::Clipboard;
use crate::wire::{self, Header};
use base64::{engine::general_purpose::STANDARD, Engine};
pub use policy::Error as ProtocolError;
use std::io::{self, Write};
use std::sync::{Arc, Weak};
use std::time::Instant;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Protocol(ProtocolError),
    Backend(Refusal),
    Frame,
    Disconnected,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Received {
    Subscribed,
    Stopped,
    Written,
}

pub struct ClipboardAdapter {
    backend: IsolatedClipboard,
    permit: Option<Permit>,
    policy: policy::Device,
    accepts_images: bool,
    connected: bool,
    delivery_epoch: Arc<()>,
    image_epoch: Arc<()>,
}
impl Default for ClipboardAdapter {
    fn default() -> Self {
        Self::new(IsolatedClipboard::new())
    }
}
impl ClipboardAdapter {
    pub fn new(backend: IsolatedClipboard) -> Self {
        Self {
            backend,
            permit: None,
            policy: policy::Device::new(),
            accepts_images: false,
            connected: true,
            delivery_epoch: Arc::new(()),
            image_epoch: Arc::default(),
        }
    }
    pub fn opt_in(&mut self) -> Result<(), Error> {
        if !self.connected {
            return Err(Error::Disconnected);
        }
        let permit = self.backend.opt_in().map_err(Error::Backend)?;
        self.accepts_images = false;
        self.policy.revoke();
        self.policy.opt_in();
        self.permit = Some(permit);
        self.delivery_epoch = Arc::new(());
        Ok(())
    }
    pub fn revoke(&mut self) {
        self.accepts_images = false;
        self.policy.revoke();
        self.backend.revoke();
        self.permit = None;
        self.delivery_epoch = Arc::new(());
    }
    pub fn set_locked(&mut self, locked: bool) {
        self.policy.set_locked(locked);
        self.backend.set_locked(locked);
        if locked {
            self.accepts_images = false;
            self.permit = None;
            self.delivery_epoch = Arc::new(());
        }
    }
    pub fn disconnect(&mut self) {
        self.revoke();
        self.connected = false;
    }

    pub fn receive(
        &mut self,
        header: Header,
        payload: &[u8],
        now: Instant,
    ) -> Result<Received, Error> {
        self.receive_with_images(header, payload, now, false, false)
    }
    pub fn receive_with_images(
        &mut self,
        header: Header,
        payload: &[u8],
        now: Instant,
        images: bool,
        away: bool,
    ) -> Result<Received, Error> {
        if !self.connected {
            return Err(Error::Disconnected);
        }
        if header.kind != policy::CLIPBOARD_KIND
            || header.payload_len != payload.len()
            || payload.len() > wire::max_client_payload(header.kind, images && self.takes_images())
        {
            return Err(Error::Frame);
        }
        if payload.iter().copied().find(|b| !b.is_ascii_whitespace()) != Some(b'{') {
            return Err(Error::Protocol(ProtocolError::Invalid));
        }
        let clip: crate::messages::Clipboard =
            serde_json::from_slice(payload).map_err(|_| Error::Protocol(ProtocolError::Invalid))?;
        let pastes = clip.text.as_deref().is_some_and(|s| !s.is_empty()) || clip.image.is_some();
        let image = if clip.stop != Some(true) && clip.text.as_deref().unwrap_or("").is_empty() {
            if let Some(encoded) = clip.image.as_ref() {
                if !images || !self.opted_in() {
                    return Err(Error::Protocol(ProtocolError::Disabled));
                }
                let cap = Clipboard::MAX_IMAGE_BYTES;
                if encoded.len() > cap.div_ceil(3) * 4 {
                    return Err(Error::Backend(Refusal::InvalidImage));
                }
                let bytes = STANDARD
                    .decode(encoded)
                    .map_err(|_| Error::Backend(Refusal::InvalidImage))?;
                if bytes.len() > cap || Clipboard::image_type(&bytes).is_none() {
                    return Err(Error::Backend(Refusal::InvalidImage));
                }
                Some(bytes)
            } else {
                None
            }
        } else {
            None
        };
        if image.is_none() && payload.len() > policy::MAX_PAYLOAD {
            return Err(Error::Frame);
        }
        let action = if clip.stop == Some(true) {
            policy::ClipboardAction::Stop
        } else if let Some(text) = clip.text.filter(|t| !t.is_empty()) {
            if text.len() > policy::MAX_TEXT {
                return Err(Error::Protocol(ProtocolError::Oversize));
            }
            if text.contains('\0') {
                return Err(Error::Backend(Refusal::InvalidText));
            }
            policy::ClipboardAction::Text(text)
        } else {
            policy::ClipboardAction::Subscribe
        };
        let action = self
            .policy
            .receive_action(action, now)
            .map_err(Error::Protocol)?;
        if clip.stop == Some(true) || clip.accepts.is_some() || !pastes {
            self.accepts_images = clip.stop != Some(true) && clip.accepts.unwrap_or(0) >= 2;
        }
        if !self.accepts_images {
            self.image_epoch = Arc::default();
            self.policy.drop_images();
        }
        if let Some(image) = image {
            let permit = self
                .permit
                .as_ref()
                .ok_or(Error::Backend(Refusal::Disabled))?;
            self.backend
                .write_image(permit, image, away)
                .map_err(Error::Backend)?;
            return Ok(Received::Written);
        }
        match action {
            policy::ClipboardAction::Stop => {
                self.delivery_epoch = Arc::new(());
                Ok(Received::Stopped)
            }
            policy::ClipboardAction::Subscribe => Ok(Received::Subscribed),
            policy::ClipboardAction::Text(text) => {
                let permit = self
                    .permit
                    .as_ref()
                    .ok_or(Error::Backend(Refusal::Disabled))?;
                self.backend.write(permit, &text).map_err(Error::Backend)?;

                Ok(Received::Written)
            }
        }
    }

    pub fn local_copy(&mut self, text: &str) -> Result<(), Error> {
        if !self.connected {
            return Err(Error::Disconnected);
        }
        let permit = self
            .permit
            .as_ref()
            .ok_or(Error::Backend(Refusal::Disabled))?;
        policy::encode_clipboard(text).map_err(Error::Protocol)?;
        if text.contains('\0') {
            return Err(Error::Backend(Refusal::InvalidText));
        }
        match self.policy.enqueue(text) {
            Ok(()) | Err(policy::Error::Disabled) => {}
            Err(error) => return Err(Error::Protocol(error)),
        }
        self.backend.write(permit, text).map_err(Error::Backend)
    }

    fn take_frame(&mut self, timestamp: f64) -> Option<Vec<u8>> {
        if !self.connected {
            return None;
        }
        self.policy
            .take_pending()
            .map(|payload| wire::message(policy::CLIPBOARD_KIND, timestamp, false, &payload))
    }
    pub fn next_is_image(&self) -> bool {
        self.policy.next_is_image()
    }

    pub fn take_delivery(&mut self) -> Option<Delivery> {
        if !self.connected {
            return None;
        }
        let consent = self.permit.clone()?;
        let (image, payload) = self.policy.take_pending_content()?;
        Some(Delivery {
            image_epoch: image.then(|| Arc::downgrade(&self.image_epoch)),
            payload,
            epoch: Arc::downgrade(&self.delivery_epoch),
            consent,
        })
    }

    pub fn deliverable(&self, delivery: &Delivery) -> bool {
        self.connected
            && delivery.image_epoch.as_ref().is_none_or(|e| {
                self.takes_images() && Weak::ptr_eq(e, &Arc::downgrade(&self.image_epoch))
            })
            && Weak::ptr_eq(&delivery.epoch, &Arc::downgrade(&self.delivery_epoch))
            && self.backend.check(&delivery.consent).is_ok()
    }

    pub fn opted_in(&self) -> bool {
        self.connected
            && self
                .permit
                .as_ref()
                .is_some_and(|p| self.backend.check(p).is_ok())
    }

    pub fn takes_images(&self) -> bool {
        self.subscribed() && self.accepts_images
    }
    pub fn owned_image(&self) -> Option<&[u8]> {
        self.backend.image(self.permit.as_ref()?)
    }
    pub fn local_image(&mut self, bytes: &[u8], away: bool) -> Result<(), Error> {
        if !self.takes_images() {
            return Err(Error::Protocol(ProtocolError::Disabled));
        }
        if bytes.len() > Clipboard::image_cap(away) || Clipboard::image_type(bytes).is_none() {
            return Err(Error::Backend(Refusal::InvalidImage));
        }
        let clip = Clipboard {
            image: Some(STANDARD.encode(bytes)),
            ..Default::default()
        };
        self.policy
            .enqueue_payload(true, serde_json::to_vec(&clip).map_err(|_| Error::Frame)?)
            .map_err(Error::Protocol)
    }
    pub fn subscribed(&self) -> bool {
        self.opted_in() && self.policy.subscribed()
    }

    pub fn owned_text(&self) -> Option<String> {
        self.permit
            .as_ref()
            .and_then(|p| self.backend.read(p).ok().flatten())
    }
}

pub struct Delivery {
    image_epoch: Option<Weak<()>>,
    payload: Vec<u8>,
    epoch: Weak<()>,
    consent: Permit,
}
impl Delivery {
    pub fn is_image(&self) -> bool {
        self.image_epoch.is_some()
    }
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}
impl Drop for ClipboardAdapter {
    fn drop(&mut self) {
        self.revoke();
    }
}

pub struct ClipboardTransport<W: Write> {
    adapter: ClipboardAdapter,
    sink: Option<W>,
    pending: Option<StagedFrame>,
}
struct StagedFrame {
    bytes: Vec<u8>,
    offset: usize,
    epoch: Weak<()>,
    consent: Permit,
}
#[derive(Debug, PartialEq, Eq)]
pub enum WriteProgress {
    Idle,
    Pending,
    Complete,
}
impl<W: Write> ClipboardTransport<W> {
    pub fn new(backend: IsolatedClipboard, sink: W) -> Self {
        Self {
            adapter: ClipboardAdapter::new(backend),
            sink: Some(sink),
            pending: None,
        }
    }
    fn terminate(&mut self) {
        self.adapter.disconnect();
        self.pending = None;
        self.sink = None;
    }
    fn discard_staged(&mut self) {
        if self.pending.as_ref().is_some_and(|p| p.offset != 0) {
            self.terminate();
        } else {
            self.pending = None;
        }
    }
    pub fn opt_in(&mut self) -> Result<(), Error> {
        self.discard_staged();
        self.adapter.opt_in()
    }
    pub fn revoke(&mut self) {
        self.adapter.revoke();
        self.discard_staged();
    }
    pub fn set_locked(&mut self, locked: bool) {
        self.adapter.set_locked(locked);
        if locked {
            self.discard_staged();
        }
    }
    pub fn disconnect(&mut self) {
        self.terminate();
    }
    pub fn receive(
        &mut self,
        header: Header,
        payload: &[u8],
        now: Instant,
    ) -> Result<Received, Error> {
        let result = self.adapter.receive(header, payload, now)?;
        if result == Received::Stopped {
            self.discard_staged();
        }
        Ok(result)
    }
    pub fn local_copy(&mut self, text: &str) -> Result<(), Error> {
        self.adapter.local_copy(text)
    }

    pub fn stage(&mut self, timestamp: f64) -> bool {
        if self.pending.is_some() {
            return true;
        }
        let Some(consent) = self.adapter.permit.clone() else {
            return false;
        };
        let Some(bytes) = self.adapter.take_frame(timestamp) else {
            return false;
        };
        self.pending = Some(StagedFrame {
            bytes,
            offset: 0,
            epoch: Arc::downgrade(&self.adapter.delivery_epoch),
            consent,
        });
        true
    }

    pub fn write_once(&mut self) -> io::Result<WriteProgress> {
        if self.sink.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "clipboard transport closed",
            ));
        }
        let Some(pending) = self.pending.as_ref() else {
            return Ok(WriteProgress::Idle);
        };
        let valid = self.adapter.connected
            && Weak::ptr_eq(
                &pending.epoch,
                &Arc::downgrade(&self.adapter.delivery_epoch),
            )
            && self.adapter.backend.check(&pending.consent).is_ok();
        if !valid {
            self.discard_staged();
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "clipboard delivery revoked",
            ));
        }
        let pending = self.pending.as_mut().unwrap();
        let remaining = &pending.bytes[pending.offset..];
        let result = self.sink.as_mut().unwrap().write(remaining);
        match result {
            Ok(n) if n > 0 && n <= remaining.len() => {
                pending.offset += n;
                if pending.offset == pending.bytes.len() {
                    self.pending = None;
                    Ok(WriteProgress::Complete)
                } else {
                    Ok(WriteProgress::Pending)
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(WriteProgress::Pending)
            }
            Ok(_) => {
                self.terminate();
                Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "invalid clipboard short write",
                ))
            }
            Err(e) => {
                self.terminate();
                Err(e)
            }
        }
    }
}
impl<W: Write> Drop for ClipboardTransport<W> {
    fn drop(&mut self) {
        self.terminate();
    }
}
