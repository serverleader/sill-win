use crate::identity::{b64url, from_b64url, Fingerprint, Identity};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairedDevice {
    pub fingerprint: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(rename = "pairedAt")]
    pub paired_at: f64,
    pub method: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustList {
    pub paired: Vec<PairedDevice>,

    pub revoked: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerStatus {
    Paired,
    Revoked,
    Unknown,
}

impl TrustList {
    pub fn status(&self, fp: &Fingerprint) -> PeerStatus {
        let text = b64url(fp);

        if self.revoked.contains(&text) {
            PeerStatus::Revoked
        } else if self.paired.iter().any(|d| d.fingerprint == text) {
            PeerStatus::Paired
        } else {
            PeerStatus::Unknown
        }
    }

    fn validate(&self) -> bool {
        self.paired
            .iter()
            .map(|d| d.fingerprint.as_str())
            .chain(self.revoked.iter().map(String::as_str))
            .all(|f| from_b64url(f).is_some_and(|b| b.len() == 32))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardMode {
    #[default]
    Off,

    Window,

    Session,
}

impl ClipboardMode {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "off" => Some(Self::Off),
            "window" => Some(Self::Window),
            "session" => Some(Self::Session),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Window => "window",
            Self::Session => "session",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredClipboard {
    version: u32,
    mode: ClipboardMode,
}

impl StoredClipboard {
    fn decode(bytes: &[u8]) -> Result<ClipboardMode, String> {
        if bytes.len() > 4096 {
            return Err("settings too large".into());
        }

        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|_| "invalid settings")?;
        if !value.is_object() {
            return Err("invalid settings".into());
        }
        let stored: Self = serde_json::from_slice(bytes).map_err(|_| "invalid settings")?;
        if stored.version != 1 {
            return Err("unsupported settings".into());
        }
        Ok(stored.mode)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRemoteControl {
    version: u32,
    enabled: bool,
}

impl StoredRemoteControl {
    fn decode(bytes: &[u8]) -> Result<bool, String> {
        if bytes.len() > 4096 {
            return Err("settings too large".into());
        }
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|_| "invalid settings")?;
        if !value.is_object() {
            return Err("invalid settings".into());
        }
        let stored: Self = serde_json::from_slice(bytes).map_err(|_| "invalid settings")?;
        if stored.version != 1 {
            return Err("unsupported settings".into());
        }
        Ok(stored.enabled)
    }
}

pub trait KeyProtector: Send + Sync {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, StoreError>;
    fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>, StoreError>;
}

pub struct FileModeOnly;

impl KeyProtector for FileModeOnly {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, StoreError> {
        Ok(plain.to_vec())
    }
    fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>, StoreError> {
        Ok(sealed.to_vec())
    }
}

#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StoreError {}

fn err(what: &str, path: &Path, e: impl std::fmt::Display) -> StoreError {
    StoreError(format!("{what} {}: {e}", path.display()))
}

#[derive(Serialize, Deserialize)]
struct StoredKey {
    pkcs8: String,
    recognition: String,
}

pub struct Store {
    dir: PathBuf,
    protector: Box<dyn KeyProtector>,
}

impl Store {
    pub fn open(
        dir: impl Into<PathBuf>,
        protector: Box<dyn KeyProtector>,
    ) -> Result<Store, StoreError> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|e| err("could not create", &dir, e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
                .map_err(|e| err("could not restrict", &dir, e))?;
        }
        Ok(Store { dir, protector })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn load_quality(&self) -> Result<crate::quality_policy::Settings, StoreError> {
        let path = self.dir.join("quality.json");
        match fs::read(&path) {
            Ok(bytes) => crate::quality_policy::Settings::decode(&bytes).map_err(StoreError),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(e) => Err(err("could not read settings", &path, e)),
        }
    }
    pub fn save_quality(
        &self,
        settings: &crate::quality_policy::Settings,
    ) -> Result<(), StoreError> {
        let bytes = settings.encode().map_err(StoreError)?;
        write_private(&self.dir.join("quality.json"), &bytes, false)
    }

    pub fn load_clipboard(&self) -> Result<ClipboardMode, StoreError> {
        let path = self.dir.join("clipboard.json");
        match fs::read(&path) {
            Ok(bytes) => StoredClipboard::decode(&bytes).map_err(|e| err("damaged", &path, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ClipboardMode::Off),
            Err(e) => Err(err("could not read settings", &path, e)),
        }
    }

    pub fn save_clipboard(&self, mode: ClipboardMode) -> Result<(), StoreError> {
        let path = self.dir.join("clipboard.json");
        let bytes = serde_json::to_vec(&StoredClipboard { version: 1, mode })
            .map_err(|e| err("could not encode", &path, e))?;
        let _lock = self.lock_trust()?;
        write_private(&path, &bytes, false)
    }

    pub fn load_remote_control(&self) -> Result<bool, StoreError> {
        let path = self.dir.join("remote-control.json");
        match fs::read(&path) {
            Ok(bytes) => StoredRemoteControl::decode(&bytes).map_err(|e| err("damaged", &path, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(err("could not read settings", &path, e)),
        }
    }

    pub fn save_remote_control(&self, enabled: bool) -> Result<(), StoreError> {
        let path = self.dir.join("remote-control.json");
        let bytes = serde_json::to_vec(&StoredRemoteControl {
            version: 1,
            enabled,
        })
        .map_err(|e| err("could not encode", &path, e))?;
        let _lock = self.lock_trust()?;
        write_private(&path, &bytes, false)
    }

    pub fn lock_host(&self) -> Result<File, StoreError> {
        let path = self.dir.join("host.lock");
        let f = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| err("could not open", &path, e))?;
        f.try_lock().map_err(|_| {
            StoreError(format!(
                "{} is in use by another Sill-win host",
                self.dir.display()
            ))
        })?;
        Ok(f)
    }

    pub fn load_or_create_identity(&self) -> Result<Identity, StoreError> {
        let path = self.dir.join("identity.key");
        match fs::read(&path) {
            Ok(sealed) => {
                let plain = self.protector.unprotect(&sealed)?;
                let stored: StoredKey =
                    serde_json::from_slice(&plain).map_err(|e| err("damaged", &path, e))?;
                let pkcs8 =
                    from_b64url(&stored.pkcs8).ok_or_else(|| err("damaged", &path, "key"))?;
                let recognition: [u8; 32] = from_b64url(&stored.recognition)
                    .and_then(|r| r.try_into().ok())
                    .ok_or_else(|| err("damaged", &path, "recognition key"))?;
                Identity::from_parts(pkcs8, recognition).map_err(|e| err("damaged", &path, e.0))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let id = Identity::generate().map_err(|e| StoreError(e.0.into()))?;
                let stored = StoredKey {
                    pkcs8: b64url(id.pkcs8()),
                    recognition: b64url(&id.recognition_key),
                };
                let plain =
                    serde_json::to_vec(&stored).map_err(|e| err("could not encode", &path, e))?;
                write_private(&path, &self.protector.protect(&plain)?, true)?;
                Ok(id)
            }
            Err(e) => Err(err("could not read", &path, e)),
        }
    }

    pub fn load_trust(&self) -> Result<TrustList, StoreError> {
        let path = self.dir.join("trust.json");
        match fs::read(&path) {
            Ok(bytes) => {
                let list: TrustList =
                    serde_json::from_slice(&bytes).map_err(|e| err("damaged", &path, e))?;
                if !list.validate() {
                    return Err(err("damaged", &path, "a fingerprint is malformed"));
                }
                Ok(list)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(TrustList::default()),
            Err(e) => Err(err("could not read", &path, e)),
        }
    }

    fn lock_trust(&self) -> Result<File, StoreError> {
        let path = self.dir.join("trust.lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| err("could not open", &path, e))?;
        lock.lock().map_err(|e| err("could not lock", &path, e))?;
        Ok(lock)
    }

    pub fn while_paired<T>(
        &self,
        peer: &Fingerprint,
        effect: impl FnOnce() -> T,
    ) -> Result<Option<T>, StoreError> {
        self.while_admitted(peer, |status| status == PeerStatus::Paired, effect)
    }

    pub fn while_admitted<T>(
        &self,
        peer: &Fingerprint,
        admits: impl FnOnce(PeerStatus) -> bool,
        effect: impl FnOnce() -> T,
    ) -> Result<Option<T>, StoreError> {
        let _lock = self.lock_trust()?;
        if !admits(self.load_trust()?.status(peer)) {
            return Ok(None);
        }
        Ok(Some(effect()))
    }

    pub fn while_sharing<T>(
        &self,
        peer: &Fingerprint,
        mode: ClipboardMode,
        effect: impl FnOnce() -> T,
    ) -> Result<Option<T>, StoreError> {
        let _lock = self.lock_trust()?;
        if mode == ClipboardMode::Off
            || self.load_clipboard()? != mode
            || self.load_trust()?.status(peer) != PeerStatus::Paired
        {
            return Ok(None);
        }
        Ok(Some(effect()))
    }

    pub fn update_trust<T>(
        &self,
        change: impl FnOnce(&mut TrustList) -> T,
    ) -> Result<T, StoreError> {
        let _lock = self.lock_trust()?;
        let mut list = self.load_trust()?;
        let out = change(&mut list);
        let path = self.dir.join("trust.json");
        let bytes =
            serde_json::to_vec_pretty(&list).map_err(|e| err("could not encode", &path, e))?;
        write_private(&path, &bytes, false)?;
        Ok(out)
    }

    pub fn add_paired(&self, device: PairedDevice) -> Result<bool, StoreError> {
        self.update_trust(|t| {
            if t.revoked.contains(&device.fingerprint) {
                return false;
            }
            t.paired.retain(|d| d.fingerprint != device.fingerprint);
            t.paired.push(device);
            true
        })
    }

    pub fn revoke(&self, who: &str) -> Result<Option<String>, StoreError> {
        self.update_trust(|t| {
            let found: Vec<String> = t
                .paired
                .iter()
                .filter(|d| {
                    d.fingerprint == who || (who.len() >= 6 && d.fingerprint.starts_with(who))
                })
                .map(|d| d.fingerprint.clone())
                .collect();
            let [fp] = found.as_slice() else { return None };
            let fp = fp.clone();
            t.paired.retain(|d| d.fingerprint != fp);
            if !t.revoked.contains(&fp) {
                t.revoked.push(fp.clone());
            }
            Some(fp)
        })
    }

    pub fn unrevoke(&self, fingerprint: &str) -> Result<bool, StoreError> {
        self.update_trust(|t| {
            let before = t.revoked.len();
            t.revoked.retain(|r| r != fingerprint);
            before != t.revoked.len()
        })
    }
}

fn write_private(path: &Path, data: &[u8], create_new: bool) -> Result<(), StoreError> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options
        .open(&tmp)
        .map_err(|e| err("could not create", &tmp, e))?;
    f.write_all(data)
        .and_then(|_| f.sync_all())
        .map_err(|e| err("could not write", &tmp, e))?;
    drop(f);
    if create_new {
        let linked = fs::hard_link(&tmp, path);
        let _ = fs::remove_file(&tmp);
        return linked.map_err(|e| err("could not create", path, e));
    }
    fs::rename(&tmp, path).map_err(|e| err("could not replace", path, e))
}
