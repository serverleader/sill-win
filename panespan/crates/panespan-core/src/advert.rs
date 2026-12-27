use crate::identity::from_b64url;
use crate::messages::HOST_VERSION;
use crate::pairing::recognition_tag;
use ring::hmac;

pub const SERVICE_TYPE: &str = "_sill._tcp";

pub const TAG_KEY: &str = "r";

pub const DOOR_KEY: &str = "p";
pub const DOOR_PAIRING_REQUIRED: &str = "1";

pub const VERSION_KEY: &str = "v";

pub const FALLBACK_LABEL: &str = "PC";
const MAX_LABEL: usize = 48;

fn is_version(s: &str) -> bool {
    let mut count = 0usize;
    for part in s.split('.') {
        count += 1;
        if count > 4 || !(1..=4).contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_digit())
        {
            return false;
        }
    }
    (2..=4).contains(&count)
}

fn is_build(s: &str) -> bool {
    (1..=9).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

pub fn version_txt_value(
    version: Option<&str>,
    build: Option<&str>,
    nightly: bool,
) -> Option<String> {
    let version = version.filter(|v| is_version(v))?;
    if nightly {
        if let Some(build) = build.filter(|b| is_build(b)) {
            return Some(format!("{version} ({build})"));
        }
    }
    Some(version.to_string())
}

pub fn version_txt_shown(raw: Option<&str>) -> Option<&str> {
    let raw = raw?;
    let mut parts = raw.split(' ');
    let first = parts.next()?;
    match (parts.next(), parts.next()) {
        (None, None) => is_version(first).then_some(raw),
        (Some(second), None) => {
            let inner = second.strip_prefix('(')?.strip_suffix(')')?;
            (is_version(first) && is_build(inner)).then_some(raw)
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvertRecord {
    pub instance: String,

    pub host: String,

    pub txt: Vec<(&'static str, String)>,
}

impl AdvertRecord {
    pub fn instance_name(&self) -> String {
        format!("{}.{SERVICE_TYPE}.local", self.instance)
    }

    pub fn host_name(&self) -> String {
        format!("{}.local", self.host)
    }

    pub fn txt_value(&self, key: &str) -> Option<&str> {
        self.txt
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
}

pub fn record(
    name: &str,
    recognition_key: &[u8; 32],
    nonce: Option<[u8; 6]>,
) -> Option<AdvertRecord> {
    record_with_version(name, recognition_key, nonce, Some(HOST_VERSION))
}

pub fn record_with_version(
    name: &str,
    recognition_key: &[u8; 32],
    nonce: Option<[u8; 6]>,
    version: Option<&str>,
) -> Option<AdvertRecord> {
    let tag = recognition_tag(recognition_key, nonce)?;
    let label: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == ' ')
        .take(MAX_LABEL)
        .collect::<String>()
        .trim()
        .to_string();

    let label = if label.is_empty() {
        FALLBACK_LABEL.to_string()
    } else {
        label
    };
    let mut txt = vec![
        (TAG_KEY, tag),
        (DOOR_KEY, DOOR_PAIRING_REQUIRED.to_string()),
    ];
    if let Some(v) = version_txt_shown(version) {
        txt.push((VERSION_KEY, v.to_string()));
    }
    Some(AdvertRecord {
        host: label.replace(' ', "-"),
        instance: label,
        txt,
    })
}

pub fn tag_matches(tag: &str, recognition_key: &[u8]) -> bool {
    let Some(bytes) = from_b64url(tag) else {
        return false;
    };
    if bytes.len() != 12 {
        return false;
    }
    let k = hmac::Key::new(hmac::HMAC_SHA256, recognition_key);
    let mut msg = b"sill-tag-v1".to_vec();
    msg.extend_from_slice(&bytes[..6]);
    let mac = hmac::sign(&k, &msg);

    mac.as_ref()[..6]
        .iter()
        .zip(&bytes[6..])
        .fold(0u8, |d, (a, b)| d | (a ^ b))
        == 0
}
