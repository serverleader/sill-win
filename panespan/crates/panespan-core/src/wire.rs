pub const HEADER_LEN: usize = 14;

pub const MAX_CLIENT_PAYLOAD: usize = 1 << 20;
pub const MAX_CLIPBOARD_PAYLOAD: usize = 12 << 20;

pub fn max_client_payload(kind: u8, clipboard_images: bool) -> usize {
    if kind == kind::CLIPBOARD && clipboard_images {
        MAX_CLIPBOARD_PAYLOAD
    } else {
        MAX_CLIENT_PAYLOAD
    }
}

pub const MAX_PAIRING_PAYLOAD: usize = 4096;

pub const MAX_FRAME_PAYLOAD: usize = 32 << 20;

pub const MAX_OTHER_HOST_PAYLOAD: usize = 4 << 20;

pub const SESSION_ALPN: &[u8] = b"sill/1";
pub const PAIRING_ALPN: &[u8] = b"sill-pair/1";

pub mod kind {
    pub const PARAMETER_SETS: u8 = 0;
    pub const FRAME: u8 = 1;
    pub const WINDOW_LIST: u8 = 2;
    pub const THUMBNAIL: u8 = 3;
    pub const APP_ICON: u8 = 4;
    pub const APP_LIST: u8 = 5;
    pub const SELECT_SOURCE: u8 = 6;
    pub const LAUNCH_APP: u8 = 7;
    pub const INPUT: u8 = 8;
    pub const VIEWPORT: u8 = 9;
    pub const PING: u8 = 10;
    pub const PONG: u8 = 11;
    pub const CLIENT_STATS: u8 = 12;
    pub const TICK: u8 = 13;
    pub const CURSOR_SHAPE: u8 = 14;
    pub const WINDOW_COMMAND: u8 = 15;
    pub const HOST_SETTINGS: u8 = 16;
    pub const CHANGE_SETTINGS: u8 = 17;
    pub const MAC_INFO: u8 = 18;
    pub const PAIR_REQUEST: u8 = 19;
    pub const PAIR_RESULT: u8 = 20;
    pub const GOODBYE: u8 = 22;
    pub const HELLO: u8 = 23;
    pub const MAC_POINTER: u8 = 26;
    pub const CLIPBOARD: u8 = 32;
    pub const AUDIO: u8 = 43;
    pub const KEYFRAME_REQUEST: u8 = 44;
    pub const FILE_CHUNK: u8 = 34;
    pub const PEN: u8 = 45;
    pub const CAMERA: u8 = 46;
    pub const NEXT_DISPLAY: u8 = 47;
    pub const MICROPHONE: u8 = 48;
    pub const FILE_TRANSFER: u8 = 49;
    pub const CURSOR_KIND: u8 = 50;
    pub const UNLOCK_TYPING: u8 = 51;
    pub const BRING_TO_DESKTOP: u8 = 54;
    pub const GAMEPAD: u8 = 55;
    pub const DICTATED_BREAK: u8 = 56;
    pub const TOUCHES: u8 = 57;
    pub const MAC_STATS: u8 = 58;
    pub const CONNECTION_TEST: u8 = 62;
    pub const APP_DATES: u8 = 63;
    pub const TEXT_FOCUS: u8 = 64;
    pub const DEVICE_TAKES: u8 = 65;
}

pub fn sanitize_timestamp(ts: f64) -> f64 {
    if ts.is_finite() && ts.abs() < 1e11 {
        ts
    } else {
        0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Header {
    pub kind: u8,
    pub timestamp: f64,
    pub is_keyframe: bool,
    pub payload_len: usize,
}

impl Header {
    pub fn parse(b: &[u8]) -> Option<Header> {
        if b.len() < HEADER_LEN {
            return None;
        }
        Some(Header {
            kind: b[0],
            timestamp: sanitize_timestamp(f64::from_bits(u64::from_be_bytes(
                b[1..9].try_into().ok()?,
            ))),
            is_keyframe: b[9] == 1,
            payload_len: u32::from_be_bytes(b[10..14].try_into().ok()?) as usize,
        })
    }
}

pub fn message(kind: u8, timestamp: f64, is_keyframe: bool, payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).expect("payload under 4 GiB");
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.push(kind);
    out.extend_from_slice(&timestamp.to_bits().to_be_bytes());
    out.push(u8::from(is_keyframe));
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

pub struct Reader {
    buf: Vec<u8>,
    cap: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TooLarge(pub usize);

impl Reader {
    pub fn new(cap: usize) -> Self {
        Reader {
            buf: Vec::new(),
            cap,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn header(&self) -> Option<Header> {
        Header::parse(&self.buf)
    }

    pub fn pending_kind(&self) -> Option<u8> {
        self.buf.first().copied()
    }

    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<(Header, Vec<u8>)>, TooLarge> {
        let cap = self.cap;
        self.next_with_cap(|_| cap)
    }

    pub fn next_with_cap(
        &mut self,
        cap: impl FnOnce(u8) -> usize,
    ) -> Result<Option<(Header, Vec<u8>)>, TooLarge> {
        let Some(h) = Header::parse(&self.buf) else {
            return Ok(None);
        };
        if h.payload_len > cap(h.kind) {
            return Err(TooLarge(h.payload_len));
        }
        let end = HEADER_LEN + h.payload_len;
        if self.buf.len() < end {
            return Ok(None);
        }
        let payload = self.buf[HEADER_LEN..end].to_vec();
        self.buf.drain(..end);
        Ok(Some((h, payload)))
    }
}
