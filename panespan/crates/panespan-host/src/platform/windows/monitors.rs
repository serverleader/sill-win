use super::{clean_monitor_name, MonitorStop};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct AdapterId {
    pub(crate) high: i32,
    pub(crate) low: u32,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct SourceKey {
    pub(crate) adapter: AdapterId,
    pub(crate) id: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Bounds {
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) right: i32,
    pub(crate) bottom: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RawPath {
    pub(crate) active: bool,
    pub(crate) source: SourceKey,
    pub(crate) source_gdi_name: String,
    pub(crate) target_path: String,
    pub(crate) friendly_name: Option<String>,
    pub(crate) output_technology: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RawMonitor {
    pub(crate) gdi_name: String,
    pub(crate) hmonitor: isize,
    pub(crate) bounds: Bounds,
    pub(crate) effective_dpi: (u32, u32),
    pub(crate) primary: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MonitorBinding {
    pub(crate) key: String,
    pub(crate) source_adapter: AdapterId,
    pub(crate) source_id: u32,
    pub(crate) target_paths: Vec<String>,
    pub(crate) hmonitor: isize,
    pub(crate) bounds: Bounds,
    pub(crate) effective_dpi: (u32, u32),
    pub(crate) primary: bool,
    pub(crate) name: String,
}

impl MonitorBinding {
    pub(crate) fn stop(&self) -> MonitorStop {
        MonitorStop {
            key: self.key.clone(),
            name: self.name.clone(),
            effective_dpi: self.effective_dpi,
            left: self.bounds.left,
            top: self.bounds.top,
            right: self.bounds.right,
            bottom: self.bounds.bottom,
            primary: self.primary,
        }
    }
}

pub(crate) fn group_topology(
    paths: &[RawPath],
    monitors: &[RawMonitor],
) -> Result<Vec<MonitorBinding>, String> {
    let mut groups: BTreeMap<SourceKey, Vec<&RawPath>> = BTreeMap::new();
    let mut claimed_paths = BTreeSet::new();
    for path in paths.iter().filter(|path| path.active) {
        if path.source_gdi_name.trim().is_empty() || path.target_path.trim().is_empty() {
            return Err("active display path has an empty identity".into());
        }
        if !claimed_paths.insert(path.target_path.to_ascii_lowercase()) {
            return Err("display topology has duplicate target paths".into());
        }
        groups.entry(path.source).or_default().push(path);
    }

    let mut bindings = Vec::with_capacity(groups.len());
    let mut claimed_monitors = BTreeSet::new();
    for (source, mut members) in groups {
        members.sort_by(|left, right| left.target_path.cmp(&right.target_path));
        let target_paths: Vec<_> = members
            .iter()
            .map(|member| member.target_path.clone())
            .collect();

        let gdi_name = &members[0].source_gdi_name;
        if members
            .iter()
            .any(|member| !member.source_gdi_name.eq_ignore_ascii_case(gdi_name))
        {
            return Err("display source maps to conflicting GDI devices".into());
        }
        let matching: Vec<_> = monitors
            .iter()
            .filter(|monitor| monitor.gdi_name.eq_ignore_ascii_case(gdi_name))
            .collect();
        let [monitor] = matching.as_slice() else {
            return Err("display source does not map to one current monitor".into());
        };
        if monitor.hmonitor == 0
            || monitor.effective_dpi.0 == 0
            || monitor.effective_dpi.1 == 0
            || monitor.bounds.right <= monitor.bounds.left
            || monitor.bounds.bottom <= monitor.bounds.top
        {
            return Err("display source has an invalid current monitor".into());
        }
        if !claimed_monitors.insert(monitor.hmonitor) {
            return Err("multiple display sources map to one current monitor".into());
        }

        let mut key = format!(
            "{:08x}:{:08x}:{:08x}",
            source.adapter.high as u32, source.adapter.low, source.id
        );
        for path in &target_paths {
            use std::fmt::Write as _;
            write!(&mut key, ":{}:{path}", path.len())
                .map_err(|_| "cannot build monitor identity")?;
        }
        bindings.push(MonitorBinding {
            key,
            source_adapter: source.adapter,
            source_id: source.id,
            target_paths,
            hmonitor: monitor.hmonitor,
            bounds: monitor.bounds,
            effective_dpi: monitor.effective_dpi,
            primary: monitor.primary,
            name: clean_monitor_name(members[0].friendly_name.as_deref().unwrap_or_default()),
        });
    }
    if !bindings.is_empty() && bindings.iter().filter(|binding| binding.primary).count() != 1 {
        return Err("display topology does not have one primary monitor".into());
    }
    Ok(bindings)
}

#[cfg(windows)]
fn wide_text<const N: usize>(value: &[u16; N]) -> String {
    let end = value.iter().position(|unit| *unit == 0).unwrap_or(N);
    String::from_utf16_lossy(&value[..end])
}

#[cfg(windows)]
fn query_paths() -> Result<Vec<windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_INFO>, String> {
    use windows::Win32::Devices::Display::*;
    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};

    const MAX_TOPOLOGY_RETRIES: usize = 4;
    for _ in 0..MAX_TOPOLOGY_RETRIES {
        let mut path_count = 0;
        let mut mode_count = 0;
        let status = unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        };
        if status != ERROR_SUCCESS {
            return Err(format!(
                "GetDisplayConfigBufferSizes failed with {}",
                status.0
            ));
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let status = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if status != ERROR_SUCCESS {
            return Err(format!("QueryDisplayConfig failed with {}", status.0));
        }
        paths.truncate(path_count as usize);
        return Ok(paths);
    }
    Err("display topology kept changing during enumeration".into())
}

#[cfg(windows)]
fn source_name(
    path: &windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_INFO,
) -> Result<String, String> {
    use windows::Win32::Devices::Display::*;

    let mut request = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
    request.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
        adapterId: path.sourceInfo.adapterId,
        id: path.sourceInfo.id,
    };
    let status = unsafe { DisplayConfigGetDeviceInfo(&mut request.header) };
    if status != 0 {
        return Err(format!("DisplayConfig source name failed with {status}"));
    }
    Ok(wide_text(&request.viewGdiDeviceName))
}

#[cfg(windows)]
fn target_name(
    path: &windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_INFO,
) -> Result<(String, Option<String>), String> {
    use windows::Win32::Devices::Display::*;

    let mut request = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    request.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
        adapterId: path.targetInfo.adapterId,
        id: path.targetInfo.id,
    };
    let status = unsafe { DisplayConfigGetDeviceInfo(&mut request.header) };
    if status != 0 {
        return Err(format!("DisplayConfig target name failed with {status}"));
    }
    let friendly = wide_text(&request.monitorFriendlyDeviceName);
    Ok((
        wide_text(&request.monitorDevicePath),
        (!friendly.is_empty()).then_some(friendly),
    ))
}

#[cfg(windows)]
fn display_paths() -> Result<Vec<RawPath>, String> {
    use windows::Win32::Graphics::Gdi::DISPLAYCONFIG_PATH_ACTIVE;

    let paths: Vec<Option<RawPath>> = query_paths()?
        .into_iter()
        .map(|path| -> Result<Option<RawPath>, String> {
            if path.flags & DISPLAYCONFIG_PATH_ACTIVE == 0
                || !path.targetInfo.targetAvailable.as_bool()
            {
                return Ok(None);
            }
            let source_gdi_name = source_name(&path)?;
            let (target_path, friendly_name) = target_name(&path)?;
            Ok(Some(RawPath {
                active: true,
                source: SourceKey {
                    adapter: AdapterId {
                        high: path.sourceInfo.adapterId.HighPart,
                        low: path.sourceInfo.adapterId.LowPart,
                    },
                    id: path.sourceInfo.id,
                },
                source_gdi_name,
                target_path,
                friendly_name,
                output_technology: path.targetInfo.outputTechnology.0 as u32,
            }))
        })
        .collect::<Result<_, _>>()?;
    Ok(paths.into_iter().flatten().collect())
}

#[cfg(windows)]
fn gdi_monitors() -> Result<Vec<RawMonitor>, String> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

    unsafe extern "system" fn collect(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let monitors = unsafe { &mut *(data.0 as *mut Vec<RawMonitor>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        let info_ptr =
            &mut info as *mut MONITORINFOEXW as *mut windows::Win32::Graphics::Gdi::MONITORINFO;
        if !unsafe { GetMonitorInfoW(hmonitor, info_ptr) }.as_bool() {
            return BOOL(0);
        }
        let (mut dpi_x, mut dpi_y) = (0, 0);
        if unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err()
        {
            return BOOL(0);
        }
        let rect = info.monitorInfo.rcMonitor;
        monitors.push(RawMonitor {
            gdi_name: wide_text(&info.szDevice),
            effective_dpi: (dpi_x, dpi_y),
            hmonitor: hmonitor.0 as isize,
            bounds: Bounds {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            },
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
        BOOL(1)
    }

    let mut monitors = Vec::new();
    let data = windows::Win32::Foundation::LPARAM(&mut monitors as *mut _ as isize);
    if !unsafe { EnumDisplayMonitors(None, None, Some(collect), data) }.as_bool() {
        return Err("EnumDisplayMonitors failed".into());
    }
    Ok(monitors)
}

#[cfg(windows)]
pub(crate) fn enumerate() -> Result<Vec<MonitorBinding>, String> {
    group_topology(&display_paths()?, &gdi_monitors()?)
}

#[cfg(windows)]
pub(crate) fn resolve(key: &str) -> Result<MonitorBinding, String> {
    enumerate()?
        .into_iter()
        .find(|binding| binding.key == key)
        .ok_or_else(|| "selected monitor is no longer available".into())
}
