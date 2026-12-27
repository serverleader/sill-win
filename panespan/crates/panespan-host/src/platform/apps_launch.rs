#![cfg_attr(not(windows), allow(dead_code))]

use super::AppRecord;
use ring::digest::{digest, SHA256};
use std::collections::HashSet;

const APPS_FOLDER_URI_PREFIX: &str = "shell:AppsFolder\\";
const APPS_FOLDER_CLSID: &str = "::{4234d49b-0245-4df3-b780-3893943456e1}";
const APPS_FOLDER_KNOWN_ID: &str = "::{1e87508d-89c2-42f0-8a7e-645a0f50ca58}";
const MAX_LOG_FIELD: usize = 200;

pub(crate) type GuidParts = (u32, u16, u16, [u8; 8]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WindowMatchKind {
    Aumid,

    ExecutablePath,
}

impl WindowMatchKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Aumid => "aumid",
            Self::ExecutablePath => "exe_path",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LaunchWindowCandidate<'a> {
    pub(crate) hwnd: isize,
    pub(crate) aumid: Option<&'a str>,
    pub(crate) process_path: Option<&'a str>,
    pub(crate) eligible: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct LaunchPollSummary {
    pub(crate) new_windows: usize,
    pub(crate) eligible_new: usize,
    pub(crate) aumid_present: usize,
    pub(crate) mismatched_aumid: usize,
    pub(crate) exe_present: usize,
    pub(crate) matched: usize,
    pub(crate) admit_failed: usize,
    pub(crate) reverify_failed: usize,
}

impl LaunchPollSummary {
    pub(crate) fn reject_reason(&self, has_expected_exe: bool) -> &'static str {
        if self.reverify_failed > 0 {
            "reverify_failed"
        } else if self.admit_failed > 0 {
            "admit_failed"
        } else if self.new_windows == 0 {
            "no_new_windows"
        } else if self.eligible_new == 0 {
            "no_eligible_new_windows"
        } else if self.aumid_present == 0 && !has_expected_exe {
            "no_window_aumid_and_no_expected_exe"
        } else if self.mismatched_aumid == self.eligible_new {
            "aumid_mismatch"
        } else {
            "no_matching_window"
        }
    }
}

pub(crate) fn app_bundle_id(parsing_name: &str) -> String {
    format!(
        "win.app.{}",
        panespan_core::identity::b64url(digest(&SHA256, parsing_name.as_bytes()).as_ref())
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ShellExecuteRequest {
    pub(crate) verb: Option<&'static str>,
    pub(crate) target: String,
}

pub(crate) fn resolve_apps_folder_target(parsing_name: &str) -> Option<String> {
    if parsing_name.is_empty()
        || parsing_name.trim().is_empty()
        || parsing_name.chars().any(char::is_control)
    {
        return None;
    }

    if let Some(rest) = strip_ascii_prefix_ignore_case(parsing_name, "shell:") {
        let rest_trimmed = rest.trim_end_matches('\\').trim();
        if rest_trimmed.is_empty()
            || rest_trimmed.eq_ignore_ascii_case("AppsFolder")
            || rest_trimmed.eq_ignore_ascii_case(APPS_FOLDER_CLSID)
            || rest_trimmed.eq_ignore_ascii_case(APPS_FOLDER_KNOWN_ID)
        {
            return None;
        }
        if let Some(child) = strip_ascii_prefix_ignore_case(rest, "AppsFolder\\") {
            if child.trim().is_empty() || child.starts_with('\\') {
                return None;
            }
        }
        return Some(parsing_name.to_string());
    }

    for prefix in [APPS_FOLDER_CLSID, APPS_FOLDER_KNOWN_ID] {
        if let Some(rest) = strip_ascii_prefix_ignore_case(parsing_name, prefix) {
            let child = rest.strip_prefix('\\')?;
            if child.trim().is_empty() || child.starts_with('\\') {
                return None;
            }
            return Some(format!("{APPS_FOLDER_URI_PREFIX}{child}"));
        }
    }

    if parsing_name.starts_with("::{") {
        return Some(format!("shell:{parsing_name}"));
    }

    if is_absolute_filesystem_path(parsing_name) {
        return Some(parsing_name.to_string());
    }

    if parsing_name.starts_with('\\') {
        return None;
    }

    Some(format!("{APPS_FOLDER_URI_PREFIX}{parsing_name}"))
}

pub(crate) fn build_launch_request(record: &AppRecord) -> Result<ShellExecuteRequest, String> {
    let target = resolve_apps_folder_target(&record.local_key).ok_or_else(|| {
        format!(
            "resolve_apps_folder_target failed: invalid target bundle_id={} local_key={} match_key={}",
            sanitize_field(&record.info.bundle_id),
            sanitize_field(&record.local_key),
            sanitize_field(&record.match_key),
        )
    })?;
    Ok(ShellExecuteRequest { verb: None, target })
}

pub(crate) fn run_shell_launch(
    record: &AppRecord,
    invoke: impl FnOnce(&ShellExecuteRequest) -> (isize, u32),
) -> Result<(), String> {
    let request = build_launch_request(record)?;
    let (raw_code, last_error) = invoke(&request);
    if raw_code <= 32 {
        return Err(format_shell_execute_failure(
            record, &request, raw_code, last_error,
        ));
    }
    Ok(())
}

pub(crate) fn shell_execute_code_name(code: isize) -> &'static str {
    match code {
        0 => "SE_ERR_OOM/ERROR_OUT_OF_MEMORY",
        2 => "SE_ERR_FNF/ERROR_FILE_NOT_FOUND",
        3 => "SE_ERR_PNF/ERROR_PATH_NOT_FOUND",
        5 => "SE_ERR_ACCESSDENIED/ERROR_ACCESS_DENIED",
        8 => "SE_ERR_OOM",
        11 => "ERROR_BAD_FORMAT",
        26 => "SE_ERR_SHARE",
        27 => "SE_ERR_ASSOCINCOMPLETE",
        28 => "SE_ERR_DDETIMEOUT",
        29 => "SE_ERR_DDEFAIL",
        30 => "SE_ERR_DDEBUSY",
        31 => "SE_ERR_NOASSOC",
        32 => "SE_ERR_DLLNOTFOUND",
        _ => "UNKNOWN",
    }
}

pub(crate) fn format_shell_execute_failure(
    record: &AppRecord,
    request: &ShellExecuteRequest,
    raw_code: isize,
    last_error: u32,
) -> String {
    let verb = request.verb.unwrap_or("<default>");
    let code_name = shell_execute_code_name(raw_code);
    format!(
        "ShellExecuteW failed: code={raw_code} ({code_name}) last_error={last_error} verb={verb} target={} bundle_id={} match_key={}",
        sanitize_field(&request.target),
        sanitize_field(&record.info.bundle_id),
        sanitize_field(&record.match_key),
    )
}

pub(crate) fn format_unknown_app(bundle_id: &str) -> String {
    format!(
        "AppsFolder lookup failed: unknown app (bundle_id={})",
        sanitize_field(bundle_id)
    )
}

pub(crate) fn parse_guid(text: &str) -> Option<GuidParts> {
    let inner = text.strip_prefix('{')?.strip_suffix('}')?;
    if !inner.is_ascii() || inner.len() != 36 {
        return None;
    }
    let mut parts = inner.split('-');
    let p1 = parts.next()?;
    let p2 = parts.next()?;
    let p3 = parts.next()?;
    let p4 = parts.next()?;
    let p5 = parts.next()?;
    if parts.next().is_some()
        || p1.len() != 8
        || p2.len() != 4
        || p3.len() != 4
        || p4.len() != 4
        || p5.len() != 12
        || ![p1, p2, p3, p4, p5]
            .into_iter()
            .all(|group| group.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return None;
    }
    let data1 = u32::from_str_radix(p1, 16).ok()?;
    let data2 = u16::from_str_radix(p2, 16).ok()?;
    let data3 = u16::from_str_radix(p3, 16).ok()?;
    let mut data4 = [0u8; 8];
    data4[0] = u8::from_str_radix(p4.get(0..2)?, 16).ok()?;
    data4[1] = u8::from_str_radix(p4.get(2..4)?, 16).ok()?;
    for i in 0..6 {
        data4[2 + i] = u8::from_str_radix(p5.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some((data1, data2, data3, data4))
}

pub(crate) fn split_known_folder_aumid(raw: &str) -> Option<(GuidParts, &str)> {
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    let mut candidate = raw;
    if let Some(rest) = strip_ascii_prefix_ignore_case(candidate, APPS_FOLDER_URI_PREFIX) {
        candidate = rest;
    }
    for prefix in [APPS_FOLDER_CLSID, APPS_FOLDER_KNOWN_ID] {
        if let Some(rest) = strip_ascii_prefix_ignore_case(candidate, prefix) {
            candidate = rest.strip_prefix('\\')?;
            break;
        }
    }
    let (guid_str, rel) = candidate.split_once('\\')?;
    let guid = parse_guid(guid_str)?;
    if rel.is_empty()
        || rel.trim().is_empty()
        || rel.starts_with(['\\', '/'])
        || rel
            .split(['\\', '/'])
            .any(|seg| seg.is_empty() || seg == "..")
    {
        return None;
    }
    Some((guid, rel))
}

pub(crate) fn normalize_windows_exe_path(path: &str) -> Option<String> {
    if path.is_empty() || path.trim().is_empty() || path.chars().any(char::is_control) {
        return None;
    }
    let stripped = if let Some(unc) = strip_ascii_prefix_ignore_case(path, r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(local) = path.strip_prefix(r"\\?\") {
        local.to_string()
    } else {
        path.to_string()
    };
    let slash_norm = stripped.replace('/', "\\");
    if !is_absolute_filesystem_path(&slash_norm) {
        return None;
    }
    let (prefix, rest) = if let Some(unc_tail) = slash_norm.strip_prefix(r"\\") {
        (r"\\", unc_tail)
    } else {
        ("", slash_norm.as_str())
    };
    let mut segments = Vec::new();
    for seg in rest.split('\\') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." {
            return None;
        }
        segments.push(seg.to_ascii_lowercase());
    }
    if prefix == r"\\" {
        if segments.len() < 3 {
            return None;
        }
    } else if segments.len() < 2 {
        return None;
    }
    let last = segments.last()?;
    if !(last.ends_with(".exe") || last.ends_with(".com")) {
        return None;
    }
    Some(format!("{prefix}{}", segments.join("\\")))
}

pub(crate) fn resolve_expected_exe_path(
    parsing_name: &str,
    match_key: &str,
    link_target: Option<&str>,
    resolve_known_folder: impl Fn(GuidParts) -> Option<String>,
) -> Option<String> {
    if let Some(target) = link_target {
        if let Some(norm) = normalize_windows_exe_path(target) {
            return Some(norm);
        }
    }
    for candidate in [match_key, parsing_name] {
        if let Some(norm) = normalize_windows_exe_path(candidate) {
            return Some(norm);
        }
        if let Some((guid, rel)) = split_known_folder_aumid(candidate) {
            if let Some(folder) = resolve_known_folder(guid) {
                let joined = format!("{}\\{rel}", folder.trim_end_matches(['\\', '/']));
                if let Some(norm) = normalize_windows_exe_path(&joined) {
                    return Some(norm);
                }
            }
        }
    }
    None
}

pub(crate) fn candidate_matches_record(
    aumid: Option<&str>,
    process_path: Option<&str>,
    expected_match_key: &str,
    expected_exe: Option<&str>,
) -> Option<WindowMatchKind> {
    if let Some(window_aumid) = aumid.filter(|v| !v.is_empty()) {
        return window_aumid
            .eq_ignore_ascii_case(expected_match_key)
            .then_some(WindowMatchKind::Aumid);
    }
    let expected = expected_exe.and_then(normalize_windows_exe_path)?;
    let actual = process_path.and_then(normalize_windows_exe_path)?;
    (actual == expected).then_some(WindowMatchKind::ExecutablePath)
}

pub(crate) fn matching_launch_candidates<'a>(
    baseline: &HashSet<isize>,
    candidates: impl IntoIterator<Item = LaunchWindowCandidate<'a>>,
    expected_match_key: &str,
    expected_exe: Option<&str>,
) -> (Vec<(isize, WindowMatchKind)>, LaunchPollSummary) {
    let mut matched = Vec::new();
    let mut summary = LaunchPollSummary::default();
    for candidate in candidates {
        if baseline.contains(&candidate.hwnd) {
            continue;
        }
        summary.new_windows += 1;
        if !candidate.eligible {
            continue;
        }
        summary.eligible_new += 1;
        let has_aumid = candidate.aumid.is_some_and(|v| !v.is_empty());
        if has_aumid {
            summary.aumid_present += 1;
        }
        if candidate.process_path.is_some_and(|v| !v.is_empty()) {
            summary.exe_present += 1;
        }
        if let Some(kind) = candidate_matches_record(
            candidate.aumid,
            candidate.process_path,
            expected_match_key,
            expected_exe,
        ) {
            summary.matched += 1;
            matched.push((candidate.hwnd, kind));
        } else if has_aumid {
            summary.mismatched_aumid += 1;
        }
    }
    (matched, summary)
}

pub(crate) fn exe_basename(path: Option<&str>) -> String {
    match path
        .and_then(|p| p.rsplit(['\\', '/']).next())
        .filter(|name| !name.is_empty())
    {
        Some(name) => sanitize_field(name),
        None => "<none>".into(),
    }
}

fn sanitize_match_key(raw: &str) -> String {
    let slash_norm = raw.replace('/', "\\");
    let is_aumid_prefixed = split_known_folder_aumid(raw).is_some()
        || strip_ascii_prefix_ignore_case(raw, "shell:").is_some()
        || raw.starts_with("::{");
    let is_path_valued = !is_aumid_prefixed
        && (raw.starts_with(r"\\?\")
            || raw.starts_with('/')
            || raw.starts_with('\\')
            || strip_ascii_prefix_ignore_case(raw, "file:").is_some()
            || is_absolute_filesystem_path(&slash_norm)
            || raw.contains(['\\', '/']));
    if is_path_valued {
        match raw
            .rsplit(['\\', '/'])
            .next()
            .filter(|name| !name.is_empty())
        {
            Some(base) => sanitize_field(base),
            None => "<redacted>".into(),
        }
    } else {
        sanitize_field(raw)
    }
}

pub(crate) fn format_launch_matched(
    record: &AppRecord,
    window_id: u32,
    kind: WindowMatchKind,
    process_path: Option<&str>,
) -> String {
    format!(
        "App launch matched: window=#{window_id} via={} process={} bundle_id={} match_key={}",
        kind.as_str(),
        exe_basename(process_path),
        sanitize_field(&record.info.bundle_id),
        sanitize_match_key(&record.match_key),
    )
}

pub(crate) fn format_launch_timeout(record: &AppRecord, summary: &LaunchPollSummary) -> String {
    format!(
        "launched app did not create a new verified window (reason={} bundle_id={} match_key={} expected_exe={} new_windows={} eligible_new={} aumid_present={} mismatched_aumid={} exe_present={} admit_failed={} reverify_failed={})",
        summary.reject_reason(record.expected_exe.is_some()),
        sanitize_field(&record.info.bundle_id),
        sanitize_match_key(&record.match_key),
        exe_basename(record.expected_exe.as_deref()),
        summary.new_windows,
        summary.eligible_new,
        summary.aumid_present,
        summary.mismatched_aumid,
        summary.exe_present,
        summary.admit_failed,
        summary.reverify_failed,
    )
}

fn strip_ascii_prefix_ignore_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    if value.len() < prefix.len() || !value.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, tail) = value.split_at(prefix.len());
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

fn is_absolute_filesystem_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() >= 4
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return true;
    }
    if let Some(rest) = value.strip_prefix(r"\\") {
        if let Some((host, tail)) = rest.split_once('\\') {
            return !host.is_empty() && !tail.is_empty();
        }
    }
    false
}

fn sanitize_field(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if out.len() >= MAX_LOG_FIELD {
            out.push_str("...");
            break;
        }
        if matches!(ch, '\r' | '\n' | '\t') {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "<empty>".into()
    } else {
        out
    }
}
