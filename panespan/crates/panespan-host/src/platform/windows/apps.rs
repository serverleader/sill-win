use super::{images, session_state, wide};
use crate::platform::{
    apps_launch, normalize_apps_with_resolver, wait_for_app_effect, AppIcon, AppPermit, AppRecord,
};
use panespan_core::messages::{AppInfo, LockState};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;
use windows::core::{Interface, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{GetLastError, SetLastError, PROPERTYKEY, WIN32_ERROR};
use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2,
    IShellItemImageFactory, SHGetKnownFolderItem, SHGetKnownFolderPath, ShellExecuteW,
    KF_FLAG_DEFAULT, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY, SIIGBF_BIGGERSIZEOK,
    SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub(super) const APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

const LINK_TARGET_PARSING_PATH: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25),
    pid: 2,
};

enum Command {
    Launch {
        id: String,
        permit: AppPermit,
        response: Sender<Result<(), String>>,
    },
}

pub struct AppsBackend {
    tx: Sender<Command>,
    records: Arc<Vec<AppRecord>>,
    icons: Arc<Vec<AppIcon>>,
}

struct Catalog {
    records: Vec<AppRecord>,
    icons: Vec<AppIcon>,
}

impl AppsBackend {
    pub fn new(allow_rdp: bool) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("panespan-apps-sta".into())
            .spawn(move || worker(rx, ready_tx, allow_rdp))
            .map_err(|e| format!("start AppsFolder worker: {e}"))?;
        let catalog = ready_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|e| format!("AppsFolder worker startup: {e}"))??;
        Ok(Self {
            tx,
            records: Arc::new(catalog.records),
            icons: Arc::new(catalog.icons),
        })
    }

    pub fn catalog(&self) -> Vec<AppInfo> {
        self.records
            .iter()
            .map(|record| record.info.clone())
            .collect()
    }

    pub fn records(&self) -> &[AppRecord] {
        &self.records
    }

    pub fn icons(&self) -> Vec<AppIcon> {
        self.icons.as_ref().clone()
    }

    pub fn record(&self, id: &str) -> Option<AppRecord> {
        self.records
            .iter()
            .find(|record| record.info.bundle_id == id)
            .cloned()
    }

    pub fn launch(&self, id: &str, permit: AppPermit) -> Result<AppRecord, String> {
        let record = self
            .record(id)
            .ok_or_else(|| apps_launch::format_unknown_app(id))?;
        if !permit.allowed() {
            return Err("app launch cancelled".into());
        }
        let (response, result) = mpsc::channel();
        self.tx
            .send(Command::Launch {
                id: id.to_string(),
                permit: permit.clone(),
                response,
            })
            .map_err(|_| "AppsFolder worker disconnected".to_string())?;
        wait_for_app_effect(result, Duration::from_secs(5), permit)?;
        Ok(record)
    }
}

fn owned_string(value: PWSTR) -> Result<String, String> {
    if value.is_null() {
        return Err("shell returned an empty string".into());
    }
    let text = unsafe { value.to_string() }.map_err(|e| format!("read shell text: {e}"));
    unsafe { CoTaskMemFree(Some(value.0.cast())) };
    text
}

fn shell_icon(item: &IShellItem) -> Option<Vec<u8>> {
    let factory: IShellItemImageFactory = item.cast().ok()?;
    let bitmap = unsafe {
        factory
            .GetImage(
                windows::Win32::Foundation::SIZE { cx: 64, cy: 64 },
                SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?
    };
    let encoded = images::hbitmap_png(bitmap).ok();
    unsafe {
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
    }
    encoded
}

fn resolve_known_folder((d1, d2, d3, d4): apps_launch::GuidParts) -> Option<String> {
    let guid = GUID::from_values(d1, d2, d3, d4);
    let ptr = unsafe { SHGetKnownFolderPath(&guid, KF_FLAG_DEFAULT, None).ok()? };
    owned_string(ptr).ok()
}

fn enumerate() -> Result<Catalog, String> {
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
            .map_err(|e| format!("open AppsFolder: {e}"))?;
        let items: IEnumShellItems = folder
            .BindToHandler(None, &BHID_EnumItems)
            .map_err(|e| format!("enumerate AppsFolder: {e}"))?;
        let mut raw = Vec::<(String, String, String, Option<String>, Option<Vec<u8>>)>::new();
        loop {
            let mut slot = [None];
            let mut fetched = 0;
            let status = items.Next(&mut slot, Some(&mut fetched));
            if status.is_ok() && fetched == 1 {
                let item = slot[0].take().ok_or("AppsFolder returned no item")?;
                let item2: IShellItem2 = item
                    .cast()
                    .map_err(|e| format!("read AppsFolder item properties: {e}"))?;
                let Ok(name_ptr) = item.GetDisplayName(SIGDN_NORMALDISPLAY) else {
                    continue;
                };
                let Ok(name) = owned_string(name_ptr) else {
                    continue;
                };
                let Ok(parsing_ptr) = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) else {
                    continue;
                };
                let Ok(parsing) = owned_string(parsing_ptr) else {
                    continue;
                };
                let Ok(aumid_ptr) = item2.GetString(&APP_USER_MODEL_ID) else {
                    continue;
                };
                let Ok(aumid) = owned_string(aumid_ptr) else {
                    continue;
                };
                let link_target = item2
                    .GetString(&LINK_TARGET_PARSING_PATH)
                    .ok()
                    .and_then(|ptr| owned_string(ptr).ok());
                let icon = shell_icon(&item);
                raw.push((name, parsing, aumid, link_target, icon));
            } else {
                break;
            }
        }
        let records = normalize_apps_with_resolver(
            raw.iter().map(|(name, parsing, aumid, link_target, _)| {
                (
                    name.as_str(),
                    parsing.as_str(),
                    aumid.as_str(),
                    link_target.as_deref(),
                )
            }),
            resolve_known_folder,
        );
        let icons = records
            .iter()
            .filter_map(|record| {
                raw.iter()
                    .find(|(_, parsing, _, _, _)| {
                        apps_launch::app_bundle_id(parsing) == record.info.bundle_id
                    })
                    .and_then(|(_, _, _, _, png)| png.clone())
                    .map(|png| AppIcon {
                        bundle_id: record.info.bundle_id.clone(),
                        png,
                    })
            })
            .collect();
        Ok(Catalog { records, icons })
    }
}

fn worker(rx: Receiver<Command>, ready: Sender<Result<Catalog, String>>, allow_rdp: bool) {
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if initialized.is_err() {
        let _ = ready.send(Err(format!("initialize AppsFolder STA: {initialized:?}")));
        return;
    }
    let catalog = match enumerate() {
        Ok(catalog) => catalog,
        Err(error) => {
            let _ = ready.send(Err(error));
            unsafe { CoUninitialize() };
            return;
        }
    };
    let records = catalog.records.clone();
    if ready.send(Ok(catalog)).is_err() {
        unsafe { CoUninitialize() };
        return;
    }
    while let Ok(Command::Launch {
        id,
        permit,
        response,
    }) = rx.recv()
    {
        let outcome = (|| {
            let record = records
                .iter()
                .find(|record| record.info.bundle_id == id)
                .ok_or_else(|| apps_launch::format_unknown_app(&id))?;
            if !permit.allowed() || session_state(allow_rdp) != LockState::Unlocked {
                return Err("app launch cancelled".into());
            }
            apps_launch::run_shell_launch(record, |request| {
                let verb = request.verb.map(wide);
                let verb_ptr = verb
                    .as_ref()
                    .map_or(PCWSTR::null(), |value| PCWSTR(value.as_ptr()));
                let target = wide(&request.target);
                unsafe {
                    SetLastError(WIN32_ERROR(0));
                    let result = ShellExecuteW(
                        None,
                        verb_ptr,
                        PCWSTR(target.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    );
                    (result.0 as isize, GetLastError().0)
                }
            })?;
            if !permit.allowed() || session_state(allow_rdp) != LockState::Unlocked {
                return Err("app launch cancelled".into());
            }
            Ok(())
        })();
        let _ = response.send(outcome);
    }
    unsafe { CoUninitialize() };
}
