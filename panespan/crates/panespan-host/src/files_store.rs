use panespan_core::files::{
    write_failure, Admission, FileChunk, FileNames, FilePolicy, FileReason, FileReceiver,
    FileTransfer,
};
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

pub fn default_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|p| !p.is_empty())
        .map(|p| PathBuf::from(p).join("Downloads").join("Sill"))
}

fn free_space(dir: &Path) -> Option<u64> {
    let dir = dir
        .ancestors()
        .find(|p| p.is_dir())
        .unwrap_or(Path::new("."));
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(
                dir: *const u16,
                available: *mut u64,
                total: *mut u64,
                free: *mut u64,
            ) -> i32;
        }
        let path: Vec<_> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut free = 0;

        (unsafe {
            GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } != 0)
            .then_some(free)
    }
    #[cfg(not(windows))]
    {
        let out = std::process::Command::new("df")
            .args(["-Pk", "--"])
            .arg(dir)
            .env("LC_ALL", "C")
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        std::str::from_utf8(&out.stdout)
            .ok()?
            .lines()
            .last()?
            .split_whitespace()
            .nth(3)?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    }
}
#[cfg(windows)]
fn publish_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileW(from: *const u16, to: *const u16) -> i32;
    }
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };

    if unsafe { MoveFileW(wide(from).as_ptr(), wide(to).as_ptr()) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
#[cfg(target_os = "linux")]
fn publish_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use std::{
        ffi::{c_char, CString},
        os::unix::ffi::OsStrExt,
    };
    extern "C" {
        fn renameat2(
            old_dir: i32,
            old: *const c_char,
            new_dir: i32,
            new: *const c_char,
            flags: u32,
        ) -> i32;
    }
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    const AT_FDCWD: i32 = -100;
    const RENAME_NOREPLACE: u32 = 1;

    if unsafe {
        renameat2(
            AT_FDCWD,
            from.as_ptr(),
            AT_FDCWD,
            to.as_ptr(),
            RENAME_NOREPLACE,
        )
    } != 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
#[cfg(not(any(windows, target_os = "linux")))]
fn publish_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)
}

#[cfg(not(windows))]
fn open_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
fn open_private(path: &Path) -> io::Result<File> {
    use std::{
        ffi::c_void,
        os::windows::{ffi::OsStrExt, io::FromRawHandle},
        ptr,
    };
    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        descriptor: *mut c_void,
        inherit: i32,
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            s: *const u16,
            revision: u32,
            out: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            path: *const u16,
            access: u32,
            share: u32,
            security: *const SecurityAttributes,
            creation: u32,
            flags: u32,
            template: *mut c_void,
        ) -> *mut c_void;
        fn LocalFree(p: *mut c_void) -> *mut c_void;
    }

    let acl: Vec<_> = "D:P(A;;FA;;;OW)".encode_utf16().chain(Some(0)).collect();
    let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut descriptor = ptr::null_mut();

    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let security = SecurityAttributes {
        length: size_of::<SecurityAttributes>() as u32,
        descriptor,
        inherit: 0,
    };
    const GENERIC_WRITE: u32 = 0x40000000;
    const CREATE_NEW: u32 = 1;
    const SHARE_READ_WRITE_DELETE: u32 = 7;

    unsafe {
        let handle = CreateFileW(
            path.as_ptr(),
            GENERIC_WRITE,
            SHARE_READ_WRITE_DELETE,
            &security,
            CREATE_NEW,
            0x80,
            ptr::null_mut(),
        );
        let result = if handle as isize == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(File::from_raw_handle(handle))
        };
        LocalFree(descriptor);
        result
    }
}
struct Partial {
    file: File,
    path: PathBuf,
}
impl Partial {
    fn open(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        if !fs::symlink_metadata(dir)?.is_dir() {
            return Err(io::Error::other("invalid destination"));
        }
        let mut random = [0; 16];
        SystemRandom::new()
            .fill(&mut random)
            .map_err(|_| io::Error::other("random source unavailable"))?;
        let path = dir.join(format!(".sill-part-{:032x}", u128::from_be_bytes(random)));
        let file = open_private(&path)?;
        Ok(Self { file, path })
    }
    fn publish(&self, dir: &Path, cleaned: &str) -> io::Result<String> {
        self.file.sync_all()?;
        #[cfg(windows)]
        {
            let mut ads = self.path.as_os_str().to_owned();
            ads.push(":Zone.Identifier");
            fs::write(ads, b"[ZoneTransfer]\r\nZoneId=3\r\n")?;
        }
        for n in 1..=10000 {
            let name = FileNames::candidate(cleaned, n);
            match publish_exclusive(&self.path, &dir.join(&name)) {
                Ok(()) => return Ok(name),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("no free name"))
    }
}
impl Drop for Partial {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
struct Slot(Arc<AtomicUsize>);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
struct Incoming {
    requested_drop: bool,
    receiver: FileReceiver,
    partial: Partial,
    progress: Instant,
    _slot: Slot,
}
#[derive(Default)]
pub struct FileStore {
    active: Option<Incoming>,
    arrivals: Vec<Instant>,
}
impl FileStore {
    pub fn is_busy(&self) -> bool {
        self.active.is_some()
    }
    pub fn stop(&mut self, r: FileReason) -> Option<FileTransfer> {
        self.active
            .take()
            .map(|i| FileTransfer::cancel(i.receiver.transfer, r))
    }
    pub fn tick(&mut self) -> Option<FileTransfer> {
        if self.active.as_ref()?.progress.elapsed().as_secs_f64() >= FilePolicy::STALL_LIMIT {
            self.stop(FileReason::Stalled)
        } else {
            None
        }
    }
    pub fn chunk(&mut self, p: &[u8]) -> Option<FileTransfer> {
        let i = self.active.as_mut()?;
        let result = FileChunk::decode(p)
            .ok_or(FileReason::Damaged)
            .and_then(|c| i.receiver.part(c, &mut i.partial.file));
        match result {
            Ok(ack) => {
                i.progress = Instant::now();
                Some(ack)
            }
            Err(r) => self.stop(r),
        }
    }
    pub fn control(
        &mut self,
        t: FileTransfer,
        dir: Option<&Path>,
        share: bool,
        paired: bool,
        locked: bool,
        count: &Arc<AtomicUsize>,
    ) -> Option<FileTransfer> {
        let id = t.transfer?;
        if t.op == "offer" {
            let files = t.files.unwrap_or_default();
            let now = Instant::now();
            self.arrivals
                .retain(|a| now.duration_since(*a) < Duration::from_secs(1));
            let rate = self.arrivals.len() < FilePolicy::OFFER_RATE;
            if rate {
                self.arrivals.push(now)
            }
            let admission = Admission {
                share,
                paired,
                locked,
                rate,
                busy: self.active.is_some(),
                running: count.load(Ordering::SeqCst),
            };
            let start = FilePolicy::answer(&files, admission, || dir.and_then(free_space))
                .and_then(|()| {
                    let dir = dir.ok_or(FileReason::CantSave)?;
                    count
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                            (n < FilePolicy::HOST_TRANSFERS).then_some(n + 1)
                        })
                        .map_err(|_| FileReason::Busy)?;
                    let slot = Slot(count.clone());
                    let partial = Partial::open(dir).map_err(write_failure)?;
                    self.active = Some(Incoming {
                        requested_drop: t.drop.is_some(),
                        receiver: FileReceiver::new(id, files),
                        partial,
                        progress: now,
                        _slot: slot,
                    });
                    Ok(())
                });
            return Some(match start {
                Ok(()) => FileTransfer {
                    accept: Some(true),
                    ..FileTransfer::new("answer", id)
                },
                Err(r) => FileTransfer::refused(id, r),
            });
        }
        let i = self.active.as_mut()?;
        if i.receiver.transfer != id {
            return None;
        }
        match t.op.as_str() {
            "cancel" => {
                self.active = None;
                None
            }
            "end" => {
                let dir = dir?;
                let result = i
                    .receiver
                    .verify(&t)
                    .and_then(|name| i.partial.publish(dir, &name).map_err(write_failure));
                match result {
                    Err(r) => self.stop(r),
                    Ok(name) => {
                        let place = if default_dir().as_deref() == Some(dir) {
                            "Downloads › Sill".into()
                        } else {
                            dir.to_string_lossy()
                        };
                        if let Some(mut done) = i.receiver.kept(name, &place) {
                            if i.requested_drop {
                                done.drop_refused =
                                    Some("Dropping onto a window is unavailable".into());
                            }
                            self.active = None;
                            Some(done)
                        } else {
                            match Partial::open(dir) {
                                Ok(p) => {
                                    i.partial = p;
                                    i.progress = Instant::now();
                                    None
                                }
                                Err(e) => self.stop(write_failure(e)),
                            }
                        }
                    }
                }
            }
            _ => None,
        }
    }
}
