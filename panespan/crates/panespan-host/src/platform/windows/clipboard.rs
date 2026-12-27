use super::wide;
use crate::platform::{ClipboardPermit, ClipboardSnapshot};
use panespan_core::messages::Clipboard;
use panespan_sharing::MAX_TEXT;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use windows::core::w;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, TranslateMessage, HWND_MESSAGE,
    MSG, PM_REMOVE, WINDOW_EX_STYLE, WINDOW_STYLE,
};

const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIB: u32 = 8;
const CF_BITMAP: u32 = 2;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);
const MESSAGE_POLL: Duration = Duration::from_millis(5);
const MAX_UTF16_INSPECT: usize = MAX_TEXT * 2 + 2;
const MAX_MARKER_ALLOCATION: usize = 4096;

fn fingerprint(text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.as_bytes().hash(&mut h);
    h.finish()
}

struct Owner(HWND);
impl Owner {
    fn new() -> Result<Self, String> {
        let class = wide("STATIC");
        let title = wide("Sill-win clipboard owner");
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(title.as_ptr()),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .map_err(|e| format!("create clipboard owner: {e}"))?;
        Ok(Self(window))
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) }.ok();
    }
}

struct Open;
impl Open {
    fn new(owner: &Owner) -> Result<Self, String> {
        unsafe { OpenClipboard(Some(owner.0)) }.map_err(|e| format!("open clipboard: {e}"))?;
        Ok(Self)
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe { CloseClipboard() }.ok();
    }
}

unsafe fn bytes_prefix(
    handle: HANDLE,
    inspect: usize,
    minimum: usize,
    allocation_cap: Option<usize>,
) -> Result<Vec<u8>, String> {
    let global = HGLOBAL(handle.0);
    let size = unsafe { GlobalSize(global) };
    if size < minimum || allocation_cap.is_some_and(|cap| size > cap) {
        return Err("clipboard data has an invalid size".into());
    }
    let copy = size.min(inspect);
    let ptr = unsafe { GlobalLock(global) };
    if ptr.is_null() {
        return Err("clipboard data could not be locked".into());
    }
    let value = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), copy) }.to_vec();
    unsafe { GlobalUnlock(global) }.ok();
    Ok(value)
}

struct OwnedGlobal(Option<HGLOBAL>);

impl OwnedGlobal {
    fn handle(&self) -> HANDLE {
        HANDLE(self.0.expect("owned global memory").0)
    }

    fn release(&mut self) {
        self.0 = None;
    }
}

impl Drop for OwnedGlobal {
    fn drop(&mut self) {
        if let Some(mem) = self.0.take() {
            unsafe { GlobalFree(Some(mem)) }.ok();
        }
    }
}

unsafe fn allocated(data: &[u8]) -> Result<OwnedGlobal, String> {
    let mem = unsafe { GlobalAlloc(GMEM_MOVEABLE, data.len()) }
        .map_err(|e| format!("allocate clipboard data: {e}"))?;
    let ptr = unsafe { GlobalLock(mem) };
    if ptr.is_null() {
        unsafe { GlobalFree(Some(mem)) }.ok();
        return Err("clipboard allocation could not be locked".into());
    }
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len()) };
    unsafe { GlobalUnlock(mem) }.ok();
    Ok(OwnedGlobal(Some(mem)))
}

struct Worker {
    owner: Owner,
    png: u32,
    jpeg: u32,
    marker_format: u32,
    marker: [u8; 16],
    allow_rdp: bool,
}

impl Worker {
    fn new(marker: [u8; 16], allow_rdp: bool) -> Result<Self, String> {
        let name = wide("PaneSpan.ClipboardOrigin.v1");
        let marker_format = unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) };
        let png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        let jpeg = unsafe { RegisterClipboardFormatW(w!("JFIF")) };
        if png == 0 || jpeg == 0 || marker_format == 0 {
            return Err("cannot register the clipboard origin marker".into());
        }
        Ok(Self {
            png,
            jpeg,
            owner: Owner::new()?,
            marker_format,
            marker,
            allow_rdp,
        })
    }

    fn pump_messages(&self) {
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    fn read(&self, permit: &ClipboardPermit) -> Result<Option<ClipboardSnapshot>, String> {
        if !permit.allowed() || !super::clipboard_effects_allowed(self.allow_rdp) {
            return Ok(None);
        }
        let _open = Open::new(&self.owner)?;
        let sequence = unsafe { GetClipboardSequenceNumber() };

        if let Some((last, fingerprint)) = permit.previous {
            if last == sequence {
                return Ok(Some(ClipboardSnapshot {
                    sequence,
                    fingerprint,
                    remote_origin: true,
                    text: String::new(),
                    image: None,
                }));
            }
        }
        let remote_origin = unsafe { IsClipboardFormatAvailable(self.marker_format) }.is_ok()
            && unsafe { GetClipboardData(self.marker_format) }
                .ok()
                .and_then(|h| unsafe { bytes_prefix(h, 16, 16, Some(MAX_MARKER_ALLOCATION)) }.ok())
                .is_some_and(|b| b == self.marker);
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_err() {
            let cap = permit.image_cap.min(Clipboard::MAX_IMAGE_BYTES);
            if cap == 0 || unsafe { IsClipboardFormatAvailable(CF_HDROP) }.is_ok() {
                return Ok(None);
            }
            let image = if let Some(format) = [self.png, self.jpeg]
                .into_iter()
                .find(|f| unsafe { IsClipboardFormatAvailable(*f) }.is_ok())
            {
                let handle = unsafe { GetClipboardData(format) }.map_err(|e| e.to_string())?;
                unsafe { bytes_prefix(handle, cap, 3, Some(cap)) }?
            } else if unsafe { IsClipboardFormatAvailable(CF_DIB) }.is_ok() {
                let handle = unsafe { GetClipboardData(CF_BITMAP) }.map_err(|e| e.to_string())?;
                super::images::clipboard_bitmap_png(
                    windows::Win32::Graphics::Gdi::HBITMAP(handle.0),
                    cap,
                )?
            } else {
                return Ok(None);
            };
            if image.len() > cap
                || Clipboard::image_type(&image).is_none()
                || !permit.allowed()
                || !super::clipboard_effects_allowed(self.allow_rdp)
            {
                return Ok(None);
            }
            return Ok(Some(ClipboardSnapshot {
                sequence,
                fingerprint: 0,
                remote_origin,
                text: String::new(),
                image: Some(image),
            }));
        }
        let handle = unsafe { GetClipboardData(CF_UNICODETEXT) }.map_err(|e| e.to_string())?;
        let raw = unsafe { bytes_prefix(handle, MAX_UTF16_INSPECT, 2, None) }?;
        if raw.len() < 2 || raw.len() % 2 != 0 {
            return Ok(None);
        }
        let all_words: Vec<u16> = raw
            .chunks_exact(2)
            .map(|b| u16::from_ne_bytes([b[0], b[1]]))
            .collect();
        let Some(end) = all_words.iter().position(|word| *word == 0) else {
            return Ok(None);
        };
        let text = String::from_utf16(&all_words[..end])
            .map_err(|_| "clipboard text is not UTF-16".to_string())?;
        if text.is_empty()
            || text.len() > MAX_TEXT
            || !permit.allowed()
            || !super::clipboard_effects_allowed(self.allow_rdp)
        {
            return Ok(None);
        }
        Ok(Some(ClipboardSnapshot {
            image: None,
            sequence,
            fingerprint: fingerprint(&text),
            remote_origin,
            text,
        }))
    }

    fn write(
        &self,
        text: &str,
        image: Option<Vec<u8>>,
        permit: &ClipboardPermit,
    ) -> Result<ClipboardSnapshot, String> {
        if image.is_none() && (text.is_empty() || text.len() > MAX_TEXT) {
            return Err("clipboard text is empty or over 256 KiB".into());
        }
        let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let text_bytes =
            unsafe { std::slice::from_raw_parts(utf16.as_ptr().cast::<u8>(), utf16.len() * 2) };
        let (format, data) = match image.as_deref() {
            Some(bytes) if bytes.len() <= Clipboard::MAX_IMAGE_BYTES => {
                match Clipboard::image_type(bytes) {
                    Some("public.png") => (self.png, bytes),
                    Some("public.jpeg") => (self.jpeg, bytes),
                    _ => return Err("invalid clipboard image".into()),
                }
            }
            Some(_) => return Err("oversized clipboard image".into()),
            None => (CF_UNICODETEXT, text_bytes),
        };
        let mut text_mem = unsafe { allocated(data) }?;
        let mut marker_mem = unsafe { allocated(&self.marker) }?;

        if !permit.allowed() || !super::clipboard_effects_allowed(self.allow_rdp) {
            return Err("clipboard sharing is no longer permitted".into());
        }
        let _open = Open::new(&self.owner)?;
        if !permit.allowed() || !super::clipboard_effects_allowed(self.allow_rdp) {
            return Err("clipboard sharing is no longer permitted".into());
        }
        unsafe { EmptyClipboard() }.map_err(|e| format!("empty clipboard: {e}"))?;
        unsafe { SetClipboardData(format, Some(text_mem.handle())) }
            .map_err(|e| format!("set clipboard text: {e}"))?;
        text_mem.release();

        if let Err(e) = unsafe { SetClipboardData(self.marker_format, Some(marker_mem.handle())) } {
            unsafe { EmptyClipboard() }.ok();
            return Err(format!("set clipboard origin marker: {e}"));
        }
        marker_mem.release();
        if !permit.allowed() || !super::clipboard_effects_allowed(self.allow_rdp) {
            unsafe { EmptyClipboard() }.ok();
            return Err("clipboard sharing stopped during the write".into());
        }
        let sequence = unsafe { GetClipboardSequenceNumber() };
        Ok(ClipboardSnapshot {
            sequence,
            fingerprint: if image.is_some() {
                0
            } else {
                fingerprint(text)
            },
            image,
            remote_origin: true,
            text: text.into(),
        })
    }
}

enum Command {
    Read {
        permit: ClipboardPermit,

        wanted: Arc<AtomicBool>,
        response: mpsc::Sender<Result<Option<ClipboardSnapshot>, String>>,
    },
    Write {
        image: Option<Vec<u8>>,
        text: String,
        permit: ClipboardPermit,
        response: mpsc::Sender<Result<ClipboardSnapshot, String>>,
    },
    Stop,
}

fn run(
    marker: [u8; 16],
    allow_rdp: bool,
    commands: Receiver<Command>,
    started: mpsc::Sender<Result<(), String>>,
) {
    let worker = match Worker::new(marker, allow_rdp) {
        Ok(worker) => {
            let _ = started.send(Ok(()));
            worker
        }
        Err(error) => {
            let _ = started.send(Err(error));
            return;
        }
    };
    loop {
        worker.pump_messages();
        match commands.recv_timeout(MESSAGE_POLL) {
            Ok(Command::Read {
                permit,
                wanted,
                response,
            }) => {
                if wanted.load(Ordering::SeqCst) {
                    let _ = response.send(worker.read(&permit));
                }
            }
            Ok(Command::Write {
                image,
                text,
                permit,
                response,
            }) => {
                let _ = response.send(worker.write(&text, image, &permit));
            }
            Ok(Command::Stop) => break,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    worker.pump_messages();
}

pub struct ClipboardBackend {
    commands: SyncSender<Command>,
    worker: Option<JoinHandle<()>>,
}

impl ClipboardBackend {
    pub fn new(marker: [u8; 16], allow_rdp: bool) -> Result<Self, String> {
        let (commands, receive) = mpsc::sync_channel(4);
        let (started, ready) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("panespan-clipboard".into())
            .spawn(move || run(marker, allow_rdp, receive, started))
            .map_err(|e| format!("start clipboard worker: {e}"))?;
        match ready.recv_timeout(RESPONSE_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                commands,
                worker: Some(worker),
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error)
            }
            Err(error) => {
                let _ = worker.join();
                Err(format!("start clipboard worker: {error}"))
            }
        }
    }

    pub fn read(&self, permit: ClipboardPermit) -> Result<Option<ClipboardSnapshot>, String> {
        let (response, receive) = mpsc::channel();
        let wanted = Arc::new(AtomicBool::new(true));
        self.commands
            .try_send(Command::Read {
                permit,
                wanted: wanted.clone(),
                response,
            })
            .map_err(|e| format!("queue clipboard read: {e}"))?;
        receive.recv_timeout(RESPONSE_TIMEOUT).map_err(|e| {
            wanted.store(false, Ordering::SeqCst);
            format!("clipboard read: {e}")
        })?
    }

    pub fn write_content(
        &self,
        text: &str,
        image: Option<Vec<u8>>,
        permit: ClipboardPermit,
    ) -> Result<ClipboardSnapshot, String> {
        let (response, receive) = mpsc::channel();
        let cancellation = permit.clone();
        self.commands
            .try_send(Command::Write {
                image,
                text: text.into(),
                permit,
                response,
            })
            .map_err(|e| format!("queue clipboard write: {e}"))?;

        crate::platform::wait_for_clipboard_write(receive, RESPONSE_TIMEOUT, cancellation)
    }
}

impl Drop for ClipboardBackend {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
