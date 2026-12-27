#![cfg_attr(not(windows), allow(dead_code))]

use super::{CaptureTarget, MonitorCaptureFacts};
use panespan_core::frame_geometry::WindowPresence;
use panespan_core::messages::LockState;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const MAX_INLINE_DETAIL: usize = 240;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaptureTargetKind {
    Monitor,
    Window(u32),
}

impl CaptureTargetKind {
    pub(crate) fn from_target(target: &CaptureTarget) -> Self {
        match target {
            CaptureTarget::Monitor(_) => Self::Monitor,
            CaptureTarget::Window(id) => Self::Window(*id),
        }
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Monitor => "monitor".into(),
            Self::Window(id) => format!("window #{id}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaptureRetirement {
    ReplacedBy(CaptureTargetKind),
    Stopped,
    SessionEnded,
    Revoked,
}

impl CaptureRetirement {
    pub(crate) fn label(self) -> String {
        match self {
            Self::ReplacedBy(next) => format!("replaced by {}", next.label()),
            Self::Stopped => "stopped".into(),
            Self::SessionEnded => "session ended".into(),
            Self::Revoked => "revoked".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ActiveStopReason {
    TargetUnavailable,
    Locked(LockState),
    CaptureFailed,
}

impl ActiveStopReason {
    pub(crate) fn detail(self) -> String {
        match self {
            Self::TargetUnavailable => "target unavailable (removed from catalog)".into(),
            Self::Locked(state) => format!("lock_state={state:?}"),
            Self::CaptureFailed => "capture stopped due to active-stream failure".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SinkStopReason {
    Retired(CaptureRetirement),
    ActiveFailure(ActiveStopReason),
}

impl SinkStopReason {
    pub(crate) fn retirement(self) -> Option<CaptureRetirement> {
        match self {
            Self::Retired(reason) => Some(reason),
            Self::ActiveFailure(_) => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CaptureExit {
    Retired {
        target: CaptureTargetKind,
        reason: CaptureRetirement,
    },

    ActiveFailure {
        detail: String,
    },
}

impl CaptureExit {
    pub(crate) fn format_line(&self) -> String {
        match self {
            Self::Retired { target, reason } => {
                format!("{} capture retired ({})", target.label(), reason.label())
            }
            Self::ActiveFailure { detail } => format!("The stream stopped: {detail}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaptureStep {
    StartVideo,
    ComInit,
    MtaPin,
    MediaFoundationStartup,
    IsSupported,
    Gpu,
    InteropFactory,
    BeforeCreateForMonitor,
    CreateForMonitor,
    AfterCreateForMonitor,
    BeforeCreateForWindow,
    CreateForWindow,
    AfterCreateForWindow,
    ItemSize,
    AfterItemSize,
    FramePoolCreate,
    CaptureSessionCreate,
    ConfigureSession,
    EncoderInit,
    GeometryInit,
    BeforeStartCapture,
    StartCapture,
    AfterStartCapture,
    FrameDelivery,
    FirstFrameCheck,
    FirstFramePump,
    FirstFrameGet,
    FirstFrameBlankCheck,
    FirstFrameBlankEncode,
    FirstFrameIdleCheck,
    FirstFrameIdleEncode,
    FirstFrameContentSize,
    FirstFrameContentCheck,
    FirstFrameGeometry,
    FirstFrameSurface,
    FirstFrameEncode,
    FirstFrameRebuild,
    FrameCheck,
    FramePump,
    FrameGet,
    FrameBlankCheck,
    FrameBlankEncode,
    FrameIdleCheck,
    FrameIdleEncode,
    FrameContentSize,
    FrameContentCheck,
    FrameGeometry,
    FrameSurface,
    FrameEncode,
    FrameRebuild,
}

impl CaptureStep {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::StartVideo => "start_video",
            Self::ComInit => "CoInitializeEx",
            Self::MtaPin => "CoIncrementMTAUsage",
            Self::MediaFoundationStartup => "MFStartup",
            Self::IsSupported => "GraphicsCaptureSession::IsSupported",
            Self::Gpu => "D3D11 gpu init",
            Self::InteropFactory => "IGraphicsCaptureItemInterop factory",
            Self::BeforeCreateForMonitor => "before CreateForMonitor",
            Self::CreateForMonitor => "CreateForMonitor",
            Self::AfterCreateForMonitor => "after CreateForMonitor",
            Self::BeforeCreateForWindow => "before CreateForWindow",
            Self::CreateForWindow => "CreateForWindow",
            Self::AfterCreateForWindow => "after CreateForWindow",
            Self::ItemSize => "item.Size",
            Self::AfterItemSize => "after item.Size",
            Self::FramePoolCreate => "Direct3D11CaptureFramePool::CreateFreeThreaded",
            Self::CaptureSessionCreate => "CreateCaptureSession",
            Self::ConfigureSession => "SetIsCursorCaptureEnabled",
            Self::EncoderInit => "encoder/converter init",
            Self::GeometryInit => "FrameGeometry::new",
            Self::BeforeStartCapture => "before StartCapture",
            Self::StartCapture => "StartCapture",
            Self::AfterStartCapture => "after StartCapture",
            Self::FrameDelivery => "frame delivery",
            Self::FirstFrameCheck => "first frame check",
            Self::FirstFramePump => "first frame encoder pump",
            Self::FirstFrameGet => "first frame TryGetNextFrame",
            Self::FirstFrameBlankCheck => "first frame blank check",
            Self::FirstFrameBlankEncode => "first frame blank encode",
            Self::FirstFrameIdleCheck => "first frame idle check",
            Self::FirstFrameIdleEncode => "first frame idle encode",
            Self::FirstFrameContentSize => "first frame ContentSize",
            Self::FirstFrameContentCheck => "first frame content check",
            Self::FirstFrameGeometry => "first frame geometry",
            Self::FirstFrameSurface => "first frame surface",
            Self::FirstFrameEncode => "first frame encode",
            Self::FirstFrameRebuild => "first frame rebuild",
            Self::FrameCheck => "frame check",
            Self::FramePump => "frame encoder pump",
            Self::FrameGet => "frame TryGetNextFrame",
            Self::FrameBlankCheck => "frame blank check",
            Self::FrameBlankEncode => "frame blank encode",
            Self::FrameIdleCheck => "frame idle check",
            Self::FrameIdleEncode => "frame idle encode",
            Self::FrameContentSize => "frame ContentSize",
            Self::FrameContentCheck => "frame content check",
            Self::FrameGeometry => "frame geometry",
            Self::FrameSurface => "frame surface",
            Self::FrameEncode => "frame encode",
            Self::FrameRebuild => "frame rebuild",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FrameStepKind {
    Check,
    Pump,
    Get,
    BlankCheck,
    BlankEncode,
    IdleCheck,
    IdleEncode,
    ContentSize,
    ContentCheck,
    Geometry,
    Surface,
    Encode,
    Rebuild,
}

pub(crate) fn frame_step(first_frame: bool, kind: FrameStepKind) -> CaptureStep {
    match (first_frame, kind) {
        (true, FrameStepKind::Check) => CaptureStep::FirstFrameCheck,
        (true, FrameStepKind::Pump) => CaptureStep::FirstFramePump,
        (true, FrameStepKind::Get) => CaptureStep::FirstFrameGet,
        (true, FrameStepKind::BlankCheck) => CaptureStep::FirstFrameBlankCheck,
        (true, FrameStepKind::BlankEncode) => CaptureStep::FirstFrameBlankEncode,
        (true, FrameStepKind::IdleCheck) => CaptureStep::FirstFrameIdleCheck,
        (true, FrameStepKind::IdleEncode) => CaptureStep::FirstFrameIdleEncode,
        (true, FrameStepKind::ContentSize) => CaptureStep::FirstFrameContentSize,
        (true, FrameStepKind::ContentCheck) => CaptureStep::FirstFrameContentCheck,
        (true, FrameStepKind::Geometry) => CaptureStep::FirstFrameGeometry,
        (true, FrameStepKind::Surface) => CaptureStep::FirstFrameSurface,
        (true, FrameStepKind::Encode) => CaptureStep::FirstFrameEncode,
        (true, FrameStepKind::Rebuild) => CaptureStep::FirstFrameRebuild,
        (false, FrameStepKind::Check) => CaptureStep::FrameCheck,
        (false, FrameStepKind::Pump) => CaptureStep::FramePump,
        (false, FrameStepKind::Get) => CaptureStep::FrameGet,
        (false, FrameStepKind::BlankCheck) => CaptureStep::FrameBlankCheck,
        (false, FrameStepKind::BlankEncode) => CaptureStep::FrameBlankEncode,
        (false, FrameStepKind::IdleCheck) => CaptureStep::FrameIdleCheck,
        (false, FrameStepKind::IdleEncode) => CaptureStep::FrameIdleEncode,
        (false, FrameStepKind::ContentSize) => CaptureStep::FrameContentSize,
        (false, FrameStepKind::ContentCheck) => CaptureStep::FrameContentCheck,
        (false, FrameStepKind::Geometry) => CaptureStep::FrameGeometry,
        (false, FrameStepKind::Surface) => CaptureStep::FrameSurface,
        (false, FrameStepKind::Encode) => CaptureStep::FrameEncode,
        (false, FrameStepKind::Rebuild) => CaptureStep::FrameRebuild,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HResultError {
    pub(crate) code: u32,
    pub(crate) message: String,
}

impl HResultError {
    pub(crate) fn new(code: u32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SinkFacts {
    pub(crate) control_stop: bool,
    pub(crate) guard_stopped: bool,
    pub(crate) guard_revoked: bool,
    pub(crate) inner_sink_finished: bool,
    pub(crate) inner_sink_allowed: bool,
    pub(crate) inner_sink_retired: bool,
    pub(crate) lock_state: LockState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MonitorCheckFacts {
    pub(crate) sink: SinkFacts,
    pub(crate) desktop_enabled: bool,
    pub(crate) expected: MonitorCaptureFacts,
    pub(crate) resolve: Result<MonitorCaptureFacts, String>,
    pub(crate) item_size: Option<Result<(i32, i32), HResultError>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WindowCheckFacts {
    pub(crate) sink: SinkFacts,
    pub(crate) window_id: u32,
    pub(crate) expected_owner: (u32, u32),
    pub(crate) current_owner: Option<(u32, u32)>,
    pub(crate) marked: bool,
    pub(crate) visible: bool,
    pub(crate) is_root: bool,
    pub(crate) tool_window: bool,
    pub(crate) cloaked: bool,
    pub(crate) has_title: bool,
    pub(crate) iconic: bool,
    pub(crate) allow_minimized: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct MonitorMismatch {
    pub(crate) key_changed: bool,
    pub(crate) hmonitor: Option<(isize, isize)>,
    pub(crate) effective_dpi: Option<((u32, u32), (u32, u32))>,
    pub(crate) bounds: Option<([i32; 4], [i32; 4])>,
    pub(crate) primary: Option<(bool, bool)>,
    pub(crate) expected_size_invalid: bool,
    pub(crate) item_size: Option<(Option<(i32, i32)>, (i32, i32))>,
}

impl MonitorMismatch {
    pub(crate) fn is_empty(&self) -> bool {
        !self.key_changed
            && self.hmonitor.is_none()
            && self.effective_dpi.is_none()
            && self.bounds.is_none()
            && self.primary.is_none()
            && !self.expected_size_invalid
            && self.item_size.is_none()
    }

    pub(crate) fn format_fields(&self) -> String {
        let mut parts = Vec::new();
        if self.key_changed {
            parts.push("key changed".to_string());
        }
        if let Some((expected, current)) = self.hmonitor {
            parts.push(format!(
                "hmonitor expected=0x{:x} current=0x{:x}",
                expected as usize, current as usize
            ));
        }
        if let Some((expected, current)) = self.effective_dpi {
            parts.push(format!(
                "dpi expected=({},{}) current=({},{})",
                expected.0, expected.1, current.0, current.1
            ));
        }
        if let Some((expected, current)) = self.bounds {
            parts.push(format!(
                "bounds expected=({},{},{},{}) current=({},{},{},{})",
                expected[0],
                expected[1],
                expected[2],
                expected[3],
                current[0],
                current[1],
                current[2],
                current[3]
            ));
        }
        if let Some((expected, current)) = self.primary {
            parts.push(format!("primary expected={expected} current={current}"));
        }
        if self.expected_size_invalid {
            parts.push("expected_size=invalid".to_string());
        }
        if let Some((expected, current)) = self.item_size {
            match expected {
                Some((ew, eh)) => parts.push(format!(
                    "item_size expected={ew}x{eh} current={}x{}",
                    current.0, current.1
                )),
                None => parts.push(format!(
                    "item_size expected=invalid current={}x{}",
                    current.0, current.1
                )),
            }
        }
        parts.join(", ")
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct WindowMismatch {
    pub(crate) owner_gone: bool,
    pub(crate) owner_changed: Option<((u32, u32), (u32, u32))>,
    pub(crate) unmarked: bool,
    pub(crate) not_visible: bool,
    pub(crate) not_root: bool,
    pub(crate) tool_window: bool,
    pub(crate) cloaked: bool,
    pub(crate) empty_title: bool,
    pub(crate) minimized: bool,
}

impl WindowMismatch {
    pub(crate) fn is_empty(&self) -> bool {
        !self.owner_gone
            && self.owner_changed.is_none()
            && !self.unmarked
            && !self.not_visible
            && !self.not_root
            && !self.tool_window
            && !self.cloaked
            && !self.empty_title
            && !self.minimized
    }

    pub(crate) fn format_fields(&self) -> String {
        let mut parts = Vec::new();
        if self.owner_gone {
            parts.push("owner gone (window destroyed)".to_string());
        }
        if let Some((expected, current)) = self.owner_changed {
            parts.push(format!(
                "owner expected=({},{}) current=({},{})",
                expected.0, expected.1, current.0, current.1
            ));
        }
        if self.unmarked {
            parts.push("marker property missing".to_string());
        }
        if self.not_visible {
            parts.push("not visible".to_string());
        }
        if self.not_root {
            parts.push("not root window".to_string());
        }
        if self.tool_window {
            parts.push("WS_EX_TOOLWINDOW".to_string());
        }
        if self.cloaked {
            parts.push("DWM cloaked".to_string());
        }
        if self.empty_title {
            parts.push("empty title".to_string());
        }
        if self.minimized {
            parts.push("minimized".to_string());
        }
        parts.join(", ")
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CaptureCause {
    DesktopDisabled,
    UnknownWindow,
    WrongTargetKind,
    StopFlag,
    SinkFinished {
        guard_stopped: bool,
        guard_revoked: bool,
        inner_sink_finished: bool,
        inner_sink_allowed: bool,
        inner_sink_retired: bool,
    },
    LockState(LockState),
    MonitorResolve(String),
    MonitorMismatch(MonitorMismatch),
    WindowMismatch(WindowMismatch),
    ItemSizeError(HResultError),
    InvalidDimensions {
        width: i32,
        height: i32,
    },
    UnencodableGeometry {
        width: i32,
        height: i32,
        dpi: u32,
    },
    GeometryStopped {
        expected: (i32, i32, u32),
        observed: Option<(i32, i32, u32)>,
        presence: WindowPresence,
    },
    WinRtCall(HResultError),
}

impl CaptureCause {
    pub(crate) fn is_retirement(&self) -> bool {
        match self {
            Self::StopFlag => true,
            Self::SinkFinished {
                guard_revoked,
                inner_sink_retired,
                ..
            } => *guard_revoked || *inner_sink_retired,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CaptureFailure {
    pub(crate) target: CaptureTargetKind,
    pub(crate) step: CaptureStep,
    pub(crate) cause: CaptureCause,
}

impl CaptureFailure {
    pub(crate) fn new(target: CaptureTargetKind, step: CaptureStep, cause: CaptureCause) -> Self {
        Self {
            target,
            step,
            cause,
        }
    }

    pub(crate) fn hresult(&self) -> Option<u32> {
        match &self.cause {
            CaptureCause::ItemSizeError(hr) | CaptureCause::WinRtCall(hr) => Some(hr.code),
            _ => None,
        }
    }

    pub(crate) fn format_line(&self) -> String {
        let target = self.target.label();
        let step = self.step.as_str();
        let detail = match &self.cause {
            CaptureCause::DesktopDisabled => "desktop capture disabled".to_string(),
            CaptureCause::UnknownWindow => "unknown window id".to_string(),
            CaptureCause::WrongTargetKind => "capture target is not a monitor".to_string(),
            CaptureCause::StopFlag => "control stop flag set".to_string(),
            CaptureCause::SinkFinished {
                guard_stopped,
                guard_revoked,
                inner_sink_finished,
                inner_sink_allowed,
                inner_sink_retired,
            } => format!(
                "sink finished (guard_stopped={guard_stopped}, guard_revoked={guard_revoked}, inner_sink_finished={inner_sink_finished}, inner_sink_allowed={inner_sink_allowed}, inner_sink_retired={inner_sink_retired})"
            ),
            CaptureCause::LockState(state) => format!("lock_state={state:?}"),
            CaptureCause::MonitorResolve(err) => {
                format!("monitors::resolve failed: {}", sanitize_inline(err))
            }
            CaptureCause::MonitorMismatch(mismatch) => {
                format!("monitor mismatch: {}", mismatch.format_fields())
            }
            CaptureCause::WindowMismatch(mismatch) => {
                format!("window unavailable: {}", mismatch.format_fields())
            }
            CaptureCause::ItemSizeError(hr) => format!(
                "item.Size failed: {}",
                format_hresult(hr.code, &hr.message)
            ),
            CaptureCause::InvalidDimensions { width, height } => {
                format!("dimensions {width}x{height} must be positive and even")
            }
            CaptureCause::UnencodableGeometry { width, height, dpi } => {
                format!("capture size {width}x{height}@{dpi}dpi is not encodable")
            }
            CaptureCause::GeometryStopped {
                expected,
                observed,
                presence,
            } => match observed {
                Some(obs) => format!(
                    "geometry stopped (expected={}x{}@{}dpi, observed={}x{}@{}dpi, presence={presence:?})",
                    expected.0, expected.1, expected.2, obs.0, obs.1, obs.2
                ),
                None => format!(
                    "geometry stopped (expected={}x{}@{}dpi, presence={presence:?})",
                    expected.0, expected.1, expected.2
                ),
            },
            CaptureCause::WinRtCall(hr) => {
                format!("winrt/d3d {}", format_hresult(hr.code, &hr.message))
            }
        };
        if matches!(
            self.cause,
            CaptureCause::SinkFinished {
                guard_revoked: true,
                ..
            } | CaptureCause::SinkFinished {
                inner_sink_retired: true,
                ..
            }
        ) {
            format!("{target} capture retired at {step}: {detail}")
        } else {
            format!("{target} capture failed at {step}: {detail}")
        }
    }
}

pub(crate) fn classify_post_startup_exit(
    target: CaptureTargetKind,
    latched: Option<&CaptureFailure>,
    run_error: Option<&str>,
    sink_stop: Option<SinkStopReason>,
    control_stop: bool,
    guard_revoked: bool,
) -> Option<CaptureExit> {
    if let Some(failure) = latched {
        match (&failure.cause, sink_stop) {
            (
                CaptureCause::StopFlag | CaptureCause::SinkFinished { .. },
                Some(SinkStopReason::ActiveFailure(reason)),
            ) => {
                return Some(CaptureExit::ActiveFailure {
                    detail: format!(
                        "{} capture failed at {}: {}",
                        target.label(),
                        failure.step.as_str(),
                        reason.detail()
                    ),
                });
            }
            (cause, _) if cause.is_retirement() => {
                let reason = match sink_stop {
                    Some(SinkStopReason::Retired(r)) => r,
                    _ => CaptureRetirement::Revoked,
                };
                return Some(CaptureExit::Retired { target, reason });
            }
            _ => {
                return Some(CaptureExit::ActiveFailure {
                    detail: failure.format_line(),
                });
            }
        }
    }
    if let Some(detail) = run_error {
        return Some(CaptureExit::ActiveFailure {
            detail: detail.to_string(),
        });
    }
    match sink_stop {
        Some(SinkStopReason::ActiveFailure(reason)) => Some(CaptureExit::ActiveFailure {
            detail: format!("{} capture failed: {}", target.label(), reason.detail()),
        }),
        Some(SinkStopReason::Retired(reason)) => Some(CaptureExit::Retired { target, reason }),
        None if control_stop || guard_revoked => Some(CaptureExit::Retired {
            target,
            reason: CaptureRetirement::Revoked,
        }),
        None => None,
    }
}

pub(crate) fn format_post_startup_exit(
    target: CaptureTargetKind,
    latched: Option<&CaptureFailure>,
    run_error: Option<&str>,
    sink_stop: Option<SinkStopReason>,
    control_stop: bool,
    guard_revoked: bool,
) -> Option<String> {
    classify_post_startup_exit(
        target,
        latched,
        run_error,
        sink_stop,
        control_stop,
        guard_revoked,
    )
    .map(|exit| exit.format_line())
}

pub(crate) fn check_monitor_start_prereqs(
    desktop_enabled: bool,
    lock_state: LockState,
) -> Result<(), CaptureCause> {
    if !desktop_enabled {
        return Err(CaptureCause::DesktopDisabled);
    }
    if lock_state != LockState::Unlocked {
        return Err(CaptureCause::LockState(lock_state));
    }
    Ok(())
}

pub(crate) fn check_sink(sink: &SinkFacts) -> Result<(), CaptureCause> {
    if sink.control_stop {
        return Err(CaptureCause::StopFlag);
    }
    if sink.guard_stopped
        || sink.guard_revoked
        || sink.inner_sink_finished
        || !sink.inner_sink_allowed
        || sink.inner_sink_retired
    {
        return Err(CaptureCause::SinkFinished {
            guard_stopped: sink.guard_stopped,
            guard_revoked: sink.guard_revoked,
            inner_sink_finished: sink.inner_sink_finished,
            inner_sink_allowed: sink.inner_sink_allowed,
            inner_sink_retired: sink.inner_sink_retired,
        });
    }
    if sink.lock_state != LockState::Unlocked {
        return Err(CaptureCause::LockState(sink.lock_state));
    }
    Ok(())
}

pub(crate) fn diagnose_early_exit(sink: &SinkFacts) -> CaptureCause {
    check_sink(sink)
        .err()
        .unwrap_or(CaptureCause::SinkFinished {
            guard_stopped: sink.guard_stopped,
            guard_revoked: sink.guard_revoked,
            inner_sink_finished: sink.inner_sink_finished,
            inner_sink_allowed: sink.inner_sink_allowed,
            inner_sink_retired: sink.inner_sink_retired,
        })
}

pub(crate) fn monitor_mismatch(
    expected: &MonitorCaptureFacts,
    current: &MonitorCaptureFacts,
    item_size: Option<(i32, i32)>,
) -> Option<MonitorMismatch> {
    let mut mismatch = MonitorMismatch::default();
    if expected.key != current.key {
        mismatch.key_changed = true;
    }
    if expected.hmonitor != current.hmonitor {
        mismatch.hmonitor = Some((expected.hmonitor, current.hmonitor));
    }
    if expected.effective_dpi != current.effective_dpi {
        mismatch.effective_dpi = Some((expected.effective_dpi, current.effective_dpi));
    }
    let exp_bounds = [expected.left, expected.top, expected.right, expected.bottom];
    let cur_bounds = [current.left, current.top, current.right, current.bottom];
    if exp_bounds != cur_bounds {
        mismatch.bounds = Some((exp_bounds, cur_bounds));
    }
    if expected.primary != current.primary {
        mismatch.primary = Some((expected.primary, current.primary));
    }
    let expected_size = expected.size();
    if expected_size.is_none() {
        mismatch.expected_size_invalid = true;
    }
    if let Some(actual) = item_size {
        if expected_size != Some(actual) {
            mismatch.item_size = Some((expected_size, actual));
        }
    }
    (!mismatch.is_empty()).then_some(mismatch)
}

pub(crate) fn check_monitor(facts: &MonitorCheckFacts) -> Result<(), CaptureCause> {
    if !facts.desktop_enabled {
        return Err(CaptureCause::DesktopDisabled);
    }
    check_sink(&facts.sink)?;
    let item_size = match &facts.item_size {
        None => None,
        Some(Ok(size)) => Some(*size),
        Some(Err(hr)) => return Err(CaptureCause::ItemSizeError(hr.clone())),
    };
    let current = match &facts.resolve {
        Ok(current) => current,
        Err(err) => return Err(CaptureCause::MonitorResolve(err.clone())),
    };
    if let Some(mismatch) = monitor_mismatch(&facts.expected, current, item_size) {
        return Err(CaptureCause::MonitorMismatch(mismatch));
    }
    Ok(())
}

pub(crate) fn check_window(facts: &WindowCheckFacts) -> Result<(), CaptureCause> {
    check_sink(&facts.sink)?;
    let mut mismatch = WindowMismatch::default();
    match facts.current_owner {
        None => mismatch.owner_gone = true,
        Some(current) if current != facts.expected_owner => {
            mismatch.owner_changed = Some((facts.expected_owner, current));
        }
        Some(_) => {}
    }
    if !facts.marked {
        mismatch.unmarked = true;
    }
    if !facts.visible {
        mismatch.not_visible = true;
    }
    if !facts.is_root {
        mismatch.not_root = true;
    }
    if facts.tool_window {
        mismatch.tool_window = true;
    }
    if facts.cloaked {
        mismatch.cloaked = true;
    }
    if !facts.has_title {
        mismatch.empty_title = true;
    }
    if !facts.allow_minimized && facts.iconic {
        mismatch.minimized = true;
    }
    if !mismatch.is_empty() {
        return Err(CaptureCause::WindowMismatch(mismatch));
    }
    Ok(())
}

pub(crate) fn checked_step<F, T, CallErr, OutErr>(
    before_step: CaptureStep,
    call_step: CaptureStep,
    after_step: CaptureStep,
    mut check: impl FnMut(CaptureStep) -> Result<F, OutErr>,
    map_call_err: impl FnOnce(CaptureStep, CallErr) -> OutErr,
    operation: impl FnOnce(F) -> Result<T, CallErr>,
) -> Result<T, OutErr> {
    let facts = check(before_step)?;
    let value = operation(facts).map_err(|err| map_call_err(call_step, err))?;
    let _ = check(after_step)?;
    Ok(value)
}

#[derive(Default)]
pub(crate) struct GuardLatch {
    stopped: AtomicBool,
    first_failure: Mutex<Option<CaptureFailure>>,
}

impl GuardLatch {
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    pub(crate) fn mark_stopped(&self) -> bool {
        !self.stopped.swap(true, Ordering::SeqCst)
    }

    pub(crate) fn saved_failure(&self) -> Option<CaptureFailure> {
        self.first_failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn check_latched(&self) -> Result<(), CaptureFailure> {
        match self.saved_failure() {
            Some(existing) => Err(existing),
            None => Ok(()),
        }
    }

    pub(crate) fn take_failure(&self) -> Option<CaptureFailure> {
        self.first_failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub(crate) fn latch_failure(&self, failure: CaptureFailure) -> CaptureFailure {
        let mut slot = self.first_failure.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = slot.as_ref() {
            existing.clone()
        } else {
            *slot = Some(failure.clone());
            failure
        }
    }

    pub(crate) fn check_step<T>(
        &self,
        check: impl FnOnce() -> Result<T, CaptureFailure>,
    ) -> Result<T, CaptureFailure> {
        if let Some(existing) = self.saved_failure() {
            return Err(existing);
        }
        match check() {
            Ok(value) => Ok(value),
            Err(failure) => Err(self.latch_failure(failure)),
        }
    }

    pub(crate) fn allow_delivery(
        &self,
        check: impl FnOnce() -> Result<(), CaptureFailure>,
        on_guard_failure: impl FnOnce(),
        on_sink_ended: impl FnOnce(),
        sink_already_ended: bool,
    ) -> bool {
        if self.is_stopped() {
            return false;
        }
        if sink_already_ended {
            let _ = self.check_step(check);
            on_sink_ended();
            return false;
        }
        match self.check_step(check) {
            Ok(()) => !self.is_stopped(),
            Err(_) => {
                on_guard_failure();
                false
            }
        }
    }
}

pub(crate) fn format_winrt_call(
    target: Option<CaptureTargetKind>,
    step: CaptureStep,
    code: u32,
    message: &str,
) -> String {
    match target {
        Some(target) => CaptureFailure::new(
            target,
            step,
            CaptureCause::WinRtCall(HResultError::new(code, message)),
        )
        .format_line(),
        None => format!(
            "capture runtime failed at {}: winrt/d3d {}",
            step.as_str(),
            format_hresult(code, message)
        ),
    }
}

fn format_hresult(code: u32, message: &str) -> String {
    let clean = sanitize_inline(message);
    if clean.is_empty() {
        format!("hr=0x{code:08x}")
    } else {
        format!("hr=0x{code:08x} ({clean})")
    }
}

fn sanitize_inline(raw: &str) -> String {
    let mut out = String::new();
    let mut last_space = true;
    for ch in raw.chars() {
        let mapped = if matches!(ch, '\r' | '\n' | '\t') {
            ' '
        } else if ch.is_control() || ch == '\u{7F}' {
            continue;
        } else {
            ch
        };
        if mapped == ' ' {
            if last_space {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        if out.chars().count() >= MAX_INLINE_DETAIL {
            break;
        }
        out.push(mapped);
    }
    out.trim().to_string()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SessionEndReason {
    ReplacedBeforeStart,
    NotTrustedBeforeStart,
    ReplacedByNewSession,
    PeerClosed,
    Goodbye {
        reason: &'static str,
        detail: Option<String>,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SessionDiag {
    pub(crate) greeted: bool,
    pub(crate) select_requests: u32,
    pub(crate) last_select: Option<&'static str>,
    pub(crate) frames_sent: u64,
    pub(crate) stream_error_logged: bool,
    pub(crate) capture_failure_detail: Option<String>,
    pub(crate) end_reason: Option<SessionEndReason>,
}

impl SessionDiag {
    pub(crate) fn record_start_skip(&mut self, lock: LockState) {
        self.capture_failure_detail = Some(format!("start_target skipped: lock_state={lock:?}"));
    }

    pub(crate) fn record_start_ineligible(
        &mut self,
        phase: &'static str,
        session_live: bool,
        sink_finished: bool,
        present: bool,
    ) {
        self.capture_failure_detail = Some(format!(
            "start_target {phase} ineligible (session_live={session_live}, sink_finished={sink_finished}, present={present})"
        ));
    }

    pub(crate) fn record_failure_detail(&mut self, detail: impl Into<String>) {
        self.capture_failure_detail = Some(detail.into());
    }

    pub(crate) fn record_goodbye(&mut self, reason: &'static str) {
        let detail = self.capture_failure_detail.take();
        self.end_reason = Some(SessionEndReason::Goodbye { reason, detail });
    }

    pub(crate) fn set_end(&mut self, reason: SessionEndReason) {
        self.end_reason.get_or_insert(reason);
    }

    pub(crate) fn format_silent_end(
        &self,
        device_short: &str,
        id: u64,
        lock: LockState,
    ) -> Option<String> {
        if self.stream_error_logged {
            return None;
        }
        let reason = match &self.end_reason {
            Some(SessionEndReason::ReplacedBeforeStart) => "replaced_before_start".to_string(),
            Some(SessionEndReason::NotTrustedBeforeStart) => "not_trusted_before_start".to_string(),
            Some(SessionEndReason::ReplacedByNewSession) => "replaced_by_new_session".to_string(),
            Some(SessionEndReason::PeerClosed) => match &self.capture_failure_detail {
                Some(detail) => format!("peer_closed (note: {})", sanitize_inline(detail)),
                None => "peer_closed".to_string(),
            },
            Some(SessionEndReason::Goodbye { reason, detail }) => match detail {
                Some(detail) => format!("goodbye({reason}: {})", sanitize_inline(detail)),
                None => format!("goodbye({reason})"),
            },
            None => "unknown_clean_exit".to_string(),
        };
        let select_info = match self.last_select {
            Some(last) => format!("selects={} last={last}", self.select_requests),
            None => format!("selects={}", self.select_requests),
        };
        Some(format!(
            "Session {device_short} #{id} end: {reason} (greeted={}, {select_info}, frames={}, lock={lock:?})",
            self.greeted, self.frames_sent
        ))
    }
}
