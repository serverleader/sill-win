use crate::identity::{b64url, from_b64url, mac_id, Fingerprint};
use crate::messages::safe_label;
use ring::rand::{SecureRandom, SystemRandom};
use ring::{hmac, pbkdf2};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;

const DAMM: [[u8; 10]; 10] = [
    [0, 3, 1, 7, 5, 9, 8, 6, 4, 2],
    [7, 0, 9, 2, 1, 5, 4, 8, 6, 3],
    [4, 2, 0, 6, 8, 7, 1, 3, 5, 9],
    [1, 7, 5, 0, 9, 8, 3, 4, 2, 6],
    [6, 1, 2, 3, 0, 4, 5, 9, 7, 8],
    [3, 6, 7, 4, 2, 0, 9, 5, 8, 1],
    [5, 8, 6, 9, 7, 2, 0, 1, 3, 4],
    [8, 9, 4, 5, 3, 6, 2, 0, 1, 7],
    [9, 4, 3, 8, 6, 1, 7, 2, 0, 5],
    [2, 5, 8, 1, 4, 3, 6, 7, 9, 0],
];
const LABEL: &str = "sill-pair-v1";
const TAG_LABEL: &[u8] = b"sill-tag-v1";
pub const PBKDF2_ROUNDS: u32 = 600_000;

pub fn damm(digits: &[u8]) -> u8 {
    digits.iter().fold(0, |i, d| DAMM[i as usize][*d as usize])
}

pub fn generate_code() -> Option<String> {
    let rng = SystemRandom::new();
    let mut digits = Vec::with_capacity(12);
    while digits.len() < 11 {
        let mut bytes = [0u8; 16];
        rng.fill(&mut bytes).ok()?;
        for b in bytes {
            if b < 250 && digits.len() < 11 {
                digits.push(b % 10);
            }
        }
    }
    digits.push(damm(&digits));
    Some(digits.iter().map(|d| char::from(b'0' + d)).collect())
}

pub fn grouped(code: &str) -> String {
    code.as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn code_key(code: &str, host_fp: &[u8]) -> Option<Vec<u8>> {
    if code.len() != 12 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut salt = LABEL.as_bytes().to_vec();
    salt.extend_from_slice(host_fp);
    let mut out = vec![0u8; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(PBKDF2_ROUNDS)?,
        &salt,
        code.as_bytes(),
        &mut out,
    );
    Some(out)
}

fn proof_message(role: &str, first: &[u8], second: &[u8]) -> Vec<u8> {
    let mut m = format!("{LABEL} {role}").into_bytes();
    m.push(0);
    m.extend_from_slice(first);
    m.extend_from_slice(second);
    m
}

pub fn device_proof(key: &[u8], device_fp: &[u8], host_fp: &[u8]) -> Vec<u8> {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&k, &proof_message("device", device_fp, host_fp))
        .as_ref()
        .to_vec()
}

pub fn host_proof(key: &[u8], host_fp: &[u8], device_fp: &[u8]) -> Vec<u8> {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&k, &proof_message("mac", host_fp, device_fp))
        .as_ref()
        .to_vec()
}

pub fn is_valid_device_proof(proof: &[u8], key: &[u8], device_fp: &[u8], host_fp: &[u8]) -> bool {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::verify(&k, &proof_message("device", device_fp, host_fp), proof).is_ok()
}

pub fn recognition_tag(key: &[u8], nonce: Option<[u8; 6]>) -> Option<String> {
    let p = match nonce {
        Some(n) => n,
        None => {
            let mut n = [0u8; 6];
            SystemRandom::new().fill(&mut n).ok()?;
            n
        }
    };
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut msg = TAG_LABEL.to_vec();
    msg.extend_from_slice(&p);
    let mac = hmac::sign(&k, &msg);
    let mut tag = p.to_vec();
    tag.extend_from_slice(&mac.as_ref()[..6]);
    Some(b64url(&tag))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    None,
    Used,
    Expired,
    Stopped,
    Cancelled,
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Accept {
        proof_m: Vec<u8>,
        method: &'static str,
    },
    Reject {
        tries_left: u32,
    },
    Busy {
        retry_after: f64,
    },
    Closed {
        reason: &'static str,
    },
}

struct Open {
    secret: [u8; 16],
    code: String,
    code_key: Vec<u8>,
    expires_at: f64,
    failures: u32,
    next_allowed_at: f64,
    last_by_source: Vec<(String, f64)>,
}

pub struct PairingWindow {
    open: Option<Open>,
    closed: CloseReason,
}

pub const WINDOW_LIFETIME: f64 = 300.0;
const MAX_FAILURES: u32 = 5;
const SOURCE_SPACING: f64 = 5.0;
const SPACING: [f64; 4] = [1.0, 2.0, 4.0, 8.0];

impl Default for PairingWindow {
    fn default() -> Self {
        PairingWindow {
            open: None,
            closed: CloseReason::None,
        }
    }
}

impl PairingWindow {
    pub fn open(&mut self, host_fp: &Fingerprint, now: f64) -> Option<(String, [u8; 16])> {
        self.open_for(host_fp, now, WINDOW_LIFETIME)
    }

    pub fn open_for(
        &mut self,
        host_fp: &Fingerprint,
        now: f64,
        lifetime: f64,
    ) -> Option<(String, [u8; 16])> {
        let code = generate_code()?;
        let mut secret = [0u8; 16];
        SystemRandom::new().fill(&mut secret).ok()?;
        let code_key = code_key(&code, host_fp)?;
        self.open = Some(Open {
            secret,
            code: code.clone(),
            code_key,
            expires_at: now + lifetime,
            failures: 0,
            next_allowed_at: 0.0,
            last_by_source: Vec::new(),
        });
        Some((code, secret))
    }

    pub fn is_open(&mut self, now: f64) -> bool {
        if self.open.as_ref().is_some_and(|w| now >= w.expires_at) {
            self.open = None;
            self.closed = CloseReason::Expired;
        }
        self.open.is_some()
    }

    pub fn close(&mut self) {
        if self.open.take().is_some() {
            self.closed = CloseReason::Cancelled;
        }
    }

    pub fn current_code(&self) -> Option<&str> {
        self.open.as_ref().map(|w| w.code.as_str())
    }

    pub fn try_proof(
        &mut self,
        method: &str,
        proof_text: &str,
        device_fp: &Fingerprint,
        host_fp: &Fingerprint,
        source: &str,
        now: f64,
    ) -> Verdict {
        if !self.is_open(now) {
            let reason = if self.closed == CloseReason::Expired {
                "expired"
            } else {
                "closed"
            };
            return Verdict::Closed { reason };
        }
        let w = self.open.as_mut().expect("is_open");
        if now < w.next_allowed_at {
            return Verdict::Busy {
                retry_after: w.next_allowed_at - now,
            };
        }
        if let Some((_, last)) = w.last_by_source.iter().find(|(s, _)| s == source) {
            if now - *last < SOURCE_SPACING {
                return Verdict::Busy {
                    retry_after: SOURCE_SPACING - (now - *last),
                };
            }
        }
        let (key, name): (Option<Vec<u8>>, &'static str) = match method {
            "qr" => (Some(w.secret.to_vec()), "qr"),
            "code" => (Some(w.code_key.clone()), "code"),
            _ => (None, ""),
        };
        w.last_by_source.retain(|(s, _)| s != source);
        w.last_by_source.push((source.to_string(), now));
        let proof = from_b64url(proof_text).unwrap_or_default();
        if let Some(key) = key {
            if is_valid_device_proof(&proof, &key, device_fp, host_fp) {
                self.open = None;
                self.closed = CloseReason::Used;
                return Verdict::Accept {
                    proof_m: host_proof(&key, host_fp, device_fp),
                    method: name,
                };
            }
        }
        w.failures += 1;
        if w.failures >= MAX_FAILURES {
            self.open = None;
            self.closed = CloseReason::Stopped;
            return Verdict::Closed { reason: "stopped" };
        }
        w.next_allowed_at = now + SPACING[(w.failures as usize - 1).min(SPACING.len() - 1)];
        Verdict::Reject {
            tries_left: MAX_FAILURES - w.failures,
        }
    }
}

pub const MAX_LINK_ADDRESSES: usize = 5;

pub const LINK_NAME_LIMIT: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkAddress {
    pub host: String,
    pub port: Option<u16>,
    pub is_ipv6: bool,
}

impl LinkAddress {
    pub fn from_socket_addr(addr: SocketAddr) -> LinkAddress {
        match addr.ip() {
            IpAddr::V4(v4) => LinkAddress {
                host: v4.to_string(),
                port: Some(addr.port()),
                is_ipv6: false,
            },
            IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    LinkAddress {
                        host: mapped.to_string(),
                        port: Some(addr.port()),
                        is_ipv6: false,
                    }
                } else {
                    LinkAddress {
                        host: v6.to_string(),
                        port: Some(addr.port()),
                        is_ipv6: true,
                    }
                }
            }
        }
    }

    pub fn text(&self) -> String {
        let host = if self.is_ipv6 {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.port {
            Some(p) => format!("{host}:{p}"),
            None => host,
        }
    }

    pub fn parse(raw: &str) -> Result<LinkAddress, PairLinkError> {
        let s = raw.trim();
        if s.is_empty()
            || s.chars()
                .any(|c| c.is_whitespace() || (c as u32) < 0x20 || (c as u32) == 0x7F)
            || s.contains('%')
            || s.to_ascii_lowercase().starts_with("sill:")
        {
            return Err(PairLinkError::Address(raw.to_string()));
        }
        let err = || PairLinkError::Address(raw.to_string());
        if let Some(after_open) = s.strip_prefix('[') {
            let close = after_open.find(']').ok_or_else(err)?;
            let host_part = &after_open[..close];
            let rest = &after_open[close + 1..];
            let port = if rest.is_empty() {
                None
            } else {
                let p = rest.strip_prefix(':').ok_or_else(err)?;
                Some(parse_port(p).ok_or_else(err)?)
            };
            let mut addr = parse_ipv6(host_part).ok_or_else(err)?;
            addr.port = port;
            return Ok(addr);
        }
        let colons = s.bytes().filter(|&b| b == b':').count();
        if colons >= 2 {
            return parse_ipv6(s).ok_or_else(err);
        }
        let (host_part, port) = if colons == 1 {
            let (h, p) = s.split_once(':').ok_or_else(err)?;
            (h, Some(parse_port(p).ok_or_else(err)?))
        } else {
            (s, None)
        };
        let mut addr = parse_host_v4_or_name(host_part).ok_or_else(err)?;
        addr.port = port;
        Ok(addr)
    }
}

fn parse_port(p: &str) -> Option<u16> {
    if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v: u16 = p.parse().ok()?;
    (v >= 1).then_some(v)
}

fn parse_ipv6(h: &str) -> Option<LinkAddress> {
    if h.is_empty() || h.contains('%') {
        return None;
    }
    let ip: Ipv6Addr = h.parse().ok()?;
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return Some(LinkAddress {
            host: mapped.to_string(),
            port: None,
            is_ipv6: false,
        });
    }
    Some(LinkAddress {
        host: ip.to_string(),
        port: None,
        is_ipv6: true,
    })
}

fn parse_host_v4_or_name(h: &str) -> Option<LinkAddress> {
    if h.is_empty() {
        return None;
    }
    let body = h.strip_suffix('.').unwrap_or(h);
    let labels: Vec<&str> = body.split('.').collect();
    let all_numeric = !labels.is_empty()
        && labels
            .iter()
            .all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()));
    if all_numeric {
        if h.ends_with('.') || labels.len() != 4 {
            return None;
        }
        for label in &labels {
            if label.len() > 3 || (*label != "0" && label.starts_with('0')) {
                return None;
            }
            let _: u8 = label.parse().ok()?;
        }
        return Some(LinkAddress {
            host: h.to_string(),
            port: None,
            is_ipv6: false,
        });
    }

    if is_inet_aton_number(h) {
        return None;
    }
    if body.is_empty() || body.len() > 253 {
        return None;
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return None;
        }
    }
    Some(LinkAddress {
        host: h.to_string(),
        port: None,
        is_ipv6: false,
    })
}

fn is_inet_aton_number(h: &str) -> bool {
    let parts: Vec<&str> = h.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return false;
    }
    parts.iter().all(|p| {
        if let Some(hex) = p.strip_prefix("0x").or_else(|| p.strip_prefix("0X")) {
            !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
        } else if p.starts_with('0') && p.len() > 1 {
            p.bytes().all(|b| (b'0'..=b'7').contains(&b))
        } else {
            !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())
        }
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairLinkError {
    NotALink,
    Version,
    Field(&'static str),
    MacIdMismatch,
    Address(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairLink {
    pub mac_id: String,
    pub fingerprint: Fingerprint,
    pub secret: [u8; 16],
    pub name: String,
    pub port: u16,
    pub addresses: Vec<LinkAddress>,
}

fn is_well_formed_mac_id(m: &str) -> bool {
    const CROCKFORD: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    m.len() == 16 && m.bytes().all(|b| CROCKFORD.contains(&b))
}

fn escape_pair_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b':') {
            out.push(b as char);
        } else {
            out.push('%');
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = (*bytes.get(i + 1)? as char).to_digit(16)?;
            let lo = (*bytes.get(i + 2)? as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

impl PairLink {
    pub fn new(
        fingerprint: Fingerprint,
        secret: [u8; 16],
        name: &str,
        port: u16,
        addresses: Vec<LinkAddress>,
    ) -> PairLink {
        let clean = safe_label(name, LINK_NAME_LIMIT);
        PairLink {
            mac_id: mac_id(&fingerprint),
            fingerprint,
            secret,
            name: if clean.is_empty() {
                "Mac".into()
            } else {
                clean
            },
            port,
            addresses: addresses.into_iter().take(MAX_LINK_ADDRESSES).collect(),
        }
    }

    pub fn to_url(&self) -> String {
        let mut items: Vec<(&str, String)> = vec![
            ("v", "1".into()),
            ("m", self.mac_id.clone()),
            ("k", b64url(&self.fingerprint)),
            ("s", b64url(&self.secret)),
            ("n", self.name.clone()),
            ("p", self.port.to_string()),
        ];
        for addr in self.addresses.iter().take(MAX_LINK_ADDRESSES) {
            items.push(("a", addr.text()));
        }
        let query: Vec<String> = items
            .into_iter()
            .map(|(k, v)| format!("{k}={}", escape_pair_value(&v)))
            .collect();
        format!("sill://pair?{}", query.join("&"))
    }

    pub fn primary_server(&self) -> Option<String> {
        let first = self.addresses.first()?;
        let port = first.port.unwrap_or(self.port);
        Some(if first.is_ipv6 {
            format!("[{}]:{port}", first.host)
        } else {
            format!("{}:{port}", first.host)
        })
    }

    pub fn parse(text: &str) -> Result<PairLink, PairLinkError> {
        let trimmed = text.trim();
        let (scheme, rest) = trimmed.split_once("://").ok_or(PairLinkError::NotALink)?;
        if !scheme.eq_ignore_ascii_case("sill") {
            return Err(PairLinkError::NotALink);
        }
        let (before_fragment, _) = rest.split_once('#').unwrap_or((rest, ""));
        let (authority_path, query) = before_fragment
            .split_once('?')
            .ok_or(PairLinkError::NotALink)?;
        let (host, path) = match authority_path.split_once('/') {
            Some((h, p)) => (h, p),
            None => (authority_path, ""),
        };
        if !host.eq_ignore_ascii_case("pair") || !path.is_empty() {
            return Err(PairLinkError::NotALink);
        }
        let mut items: Vec<(String, String)> = Vec::new();
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
            let k = percent_decode(raw_k).ok_or(PairLinkError::NotALink)?;
            let v = percent_decode(raw_v).ok_or(PairLinkError::NotALink)?;
            items.push((k, v));
        }
        let single = |key: &'static str| -> Result<&str, PairLinkError> {
            let values: Vec<&str> = items
                .iter()
                .filter(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .collect();
            if values.len() == 1 && !values[0].is_empty() {
                Ok(values[0])
            } else {
                Err(PairLinkError::Field(key))
            }
        };
        let v = single("v").map_err(|_| PairLinkError::Version)?;
        if v != "1" {
            return Err(PairLinkError::Version);
        }
        let m = single("m")?;
        if !is_well_formed_mac_id(m) {
            return Err(PairLinkError::Field("m"));
        }
        let k = single("k")?;
        let fp_bytes = from_b64url(k).ok_or(PairLinkError::Field("k"))?;
        let fingerprint: Fingerprint =
            fp_bytes.try_into().map_err(|_| PairLinkError::Field("k"))?;
        let s = single("s")?;
        let secret_bytes = from_b64url(s).ok_or(PairLinkError::Field("s"))?;
        let secret: [u8; 16] = secret_bytes
            .try_into()
            .map_err(|_| PairLinkError::Field("s"))?;
        let p = single("p")?;
        let port = parse_port(p).ok_or(PairLinkError::Field("p"))?;
        if m != mac_id(&fingerprint) {
            return Err(PairLinkError::MacIdMismatch);
        }
        let mut addresses = Vec::new();
        for (key, value) in &items {
            if key == "a" {
                addresses.push(LinkAddress::parse(value)?);
            }
        }
        let name = items
            .iter()
            .find(|(key, _)| key == "n")
            .map(|(_, value)| value.as_str())
            .unwrap_or("");
        Ok(PairLink::new(fingerprint, secret, name, port, addresses))
    }
}
