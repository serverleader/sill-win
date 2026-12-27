use crate::identity::b64url;
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::io::{self, Write};

#[derive(Debug, PartialEq)]
pub struct FileChunk<'a> {
    pub file_id: u32,
    pub name: &'a str,
    pub total_size: u64,
    pub offset: u64,
    pub data: &'a [u8],
}
impl<'a> FileChunk<'a> {
    pub const MAX_BYTES: usize = 512 * 1024;
    pub fn decode(b: &'a [u8]) -> Option<Self> {
        let n = u16::from_be_bytes(b.get(4..6)?.try_into().ok()?) as usize;
        let tail = b.get(6 + n..)?;
        Some(Self {
            file_id: u32::from_be_bytes(b[..4].try_into().ok()?),
            name: std::str::from_utf8(&b[6..6 + n]).ok()?,
            total_size: u64::from_be_bytes(tail.get(..8)?.try_into().ok()?),
            offset: u64::from_be_bytes(tail.get(8..16)?.try_into().ok()?),
            data: tail.get(16..)?,
        })
    }
    pub fn encode(&self) -> Option<Vec<u8>> {
        if self.data.len() > Self::MAX_BYTES {
            return None;
        }
        let name = self.name.as_bytes();
        let name = &name[..name.len().min(1024)];
        let mut b = Vec::with_capacity(22 + name.len() + self.data.len());
        b.extend(self.file_id.to_be_bytes());
        b.extend((name.len() as u16).to_be_bytes());
        b.extend(name);
        b.extend(self.total_size.to_be_bytes());
        b.extend(self.offset.to_be_bytes());
        b.extend(self.data);
        Some(b)
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OfferedFile {
    pub id: u32,
    pub name: String,
    pub size: u64,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub uti: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}
#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileTransfer {
    pub op: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<OfferedFile>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drop: Option<Point>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accept: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dropped_into: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drop_refused: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_picture: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub did: Option<Vec<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<i64>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileReason {
    Off,
    NotPaired,
    Locked,
    Busy,
    TooMany,
    TooBig,
    NoRoom,
    Rate,
    Declined,
    NoAnswer,
    Stalled,
    Damaged,
    Lost,
    CantSave,
    CantRead,
    NothingChosen,
    Background,
    Cancelled,
    Dark,
    TookTooLong,
}
impl FileTransfer {
    pub const MAX_PAYLOAD: usize = 512 * 1024;
    pub fn new(op: &str, id: u32) -> Self {
        Self {
            op: op.into(),
            transfer: Some(id),
            ..Default::default()
        }
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        (b.len() <= Self::MAX_PAYLOAD)
            .then(|| serde_json::from_slice(b).ok())
            .flatten()
    }
    pub fn encode(&self) -> Option<Vec<u8>> {
        let b = serde_json::to_vec(self).ok()?;
        (b.len() <= Self::MAX_PAYLOAD).then_some(b)
    }
    fn reason(op: &str, id: u32, r: FileReason) -> Self {
        Self {
            reason: serde_json::to_value(r)
                .expect("string enum")
                .as_str()
                .map(String::from),
            ..Self::new(op, id)
        }
    }
    pub fn refused(id: u32, r: FileReason) -> Self {
        Self {
            accept: Some(false),
            ..Self::reason("answer", id, r)
        }
    }
    pub fn cancel(id: u32, r: FileReason) -> Self {
        Self::reason("cancel", id, r)
    }
}
pub struct FilePolicy;
pub struct Admission {
    pub share: bool,
    pub paired: bool,
    pub locked: bool,
    pub rate: bool,
    pub busy: bool,
    pub running: usize,
}
impl FilePolicy {
    pub const TAKES: u32 = 1;
    pub const GIVES: u32 = 2;
    pub const MAX_FILES: usize = 500;
    pub const MAX_BYTES: u64 = 100_000_000_000;
    pub const KEEP_FREE: u64 = 2_000_000_000;
    pub const OFFER_RATE: usize = 2;
    pub const HOST_TRANSFERS: usize = 4;
    pub const STALL_LIMIT: f64 = 30.;
    pub const CHUNK_BYTES: usize = 64 * 1024;
    pub fn window(away: bool, active: bool, behind: bool) -> usize {
        if behind || away && active {
            65536
        } else if away || active {
            131072
        } else {
            524288
        }
    }
    pub fn answer(
        files: &[OfferedFile],
        a: Admission,
        free: impl FnOnce() -> Option<u64>,
    ) -> Result<(), FileReason> {
        use FileReason::*;
        let mut ids = HashSet::new();
        if files.is_empty() || files.iter().any(|f| !ids.insert(f.id)) {
            return Err(Damaged);
        }
        if !a.share {
            return Err(Off);
        }
        if !a.paired {
            return Err(NotPaired);
        }
        if a.locked {
            return Err(Locked);
        }
        if !a.rate {
            return Err(Rate);
        }
        if a.busy || a.running >= Self::HOST_TRANSFERS {
            return Err(Busy);
        }
        if files.len() > Self::MAX_FILES {
            return Err(TooMany);
        }
        let total = files.iter().fold(0u64, |s, f| s.saturating_add(f.size));
        if total > Self::MAX_BYTES {
            return Err(TooBig);
        }
        if free().is_some_and(|n| n < total + Self::KEEP_FREE) {
            return Err(NoRoom);
        }
        Ok(())
    }
}

fn is_format(c: char) -> bool {
    matches!(c as u32, 0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 | 0x8e2
        | 0x180e | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x2064 | 0x2066..=0x206f
        | 0xfeff | 0xfff9..=0xfffb | 0x110bd | 0x110cd | 0x13430..=0x1343f
        | 0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a | 0xe0001 | 0xe0020..=0xe007f)
}
pub struct FileNames;
impl FileNames {
    pub const MAX_BYTES: usize = 200;
    pub fn clean(s: &str) -> String {
        let mapped: String = s
            .chars()
            .filter_map(|c| match c {
                '\0' | '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*' => Some('-'),
                c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') || is_format(c) => None,
                c => Some(c),
            })
            .collect();
        let mut s = mapped
            .trim()
            .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
            .replace("..", "-");
        s = Self::candidate(&s, 1);
        let stem = s
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        if s.is_empty()
            || s.starts_with('.')
            || matches!(
                stem.as_str(),
                "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
            )
            || ["COM", "LPT"].iter().any(|p| {
                stem.strip_prefix(p).is_some_and(|v| {
                    matches!(
                        v,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            })
        {
            s.insert_str(0, "File")
        }
        Self::candidate(&s, 1)
    }
    pub fn candidate(name: &str, n: usize) -> String {
        let (base, ext) = name
            .rfind('.')
            .filter(|i| *i > 0 && name.len() - i - 1 <= 16)
            .map_or((name, ""), |i| name.split_at(i));
        let suffix = if n == 1 {
            String::new()
        } else {
            format!(" ({n})")
        };
        let mut len = base.len().min(Self::MAX_BYTES - ext.len() - suffix.len());
        while !base.is_char_boundary(len) {
            len -= 1
        }
        format!("{}{suffix}{ext}", &base[..len])
            .trim_end_matches([' ', '.'])
            .to_owned()
    }
}
pub struct FileReceiver {
    pub transfer: u32,
    files: VecDeque<OfferedFile>,
    offset: u64,
    digest: Context,
    kept: Vec<String>,
}
impl FileReceiver {
    pub fn new(transfer: u32, files: Vec<OfferedFile>) -> Self {
        Self {
            transfer,
            files: files.into(),
            offset: 0,
            digest: Context::new(&SHA256),
            kept: vec![],
        }
    }
    pub fn part(
        &mut self,
        p: FileChunk<'_>,
        w: &mut impl Write,
    ) -> Result<FileTransfer, FileReason> {
        let f = self.files.front().ok_or(FileReason::Damaged)?;
        if f.id != p.file_id
            || f.size != p.total_size
            || self.offset != p.offset
            || p.data.is_empty()
            || p.data.len() > FileChunk::MAX_BYTES
            || p.data.len() as u64 > f.size - self.offset
        {
            return Err(FileReason::Damaged);
        }
        w.write_all(p.data).map_err(write_failure)?;
        self.digest.update(p.data);
        self.offset += p.data.len() as u64;
        Ok(FileTransfer {
            file: Some(f.id),
            offset: Some(self.offset),
            ..FileTransfer::new("ack", self.transfer)
        })
    }
    pub fn verify(&self, t: &FileTransfer) -> Result<String, FileReason> {
        let f = self.files.front().ok_or(FileReason::Damaged)?;
        let digest = self.digest.clone().finish();
        let bytes = digest.as_ref();
        if t.file != Some(f.id)
            || self.offset != f.size
            || t.sha256.as_ref() != Some(&b64url(bytes))
        {
            return Err(FileReason::Damaged);
        }
        Ok(FileNames::clean(&f.name))
    }
    pub fn kept(&mut self, name: String, place: &str) -> Option<FileTransfer> {
        self.kept.push(name);
        self.files.pop_front();
        self.offset = 0;
        self.digest = Context::new(&SHA256);
        self.files.is_empty().then(|| FileTransfer {
            kept: Some(std::mem::take(&mut self.kept)),
            place: Some(place.into()),
            ..FileTransfer::new("done", self.transfer)
        })
    }
}
pub fn write_failure(e: io::Error) -> FileReason {
    if e.kind() == io::ErrorKind::StorageFull {
        FileReason::NoRoom
    } else {
        FileReason::CantSave
    }
}
