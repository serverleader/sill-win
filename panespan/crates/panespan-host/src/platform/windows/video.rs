use super::{images, GuardedSink, ThumbnailGuard};
use crate::platform::capture_diag::{
    self, checked_step, frame_step, CaptureCause, CaptureFailure, CaptureStep, CaptureTargetKind,
    FrameStepKind, HResultError,
};
use crate::platform::{
    capture_texture_copy_compatible, checked_capture_step, CaptureTextureLayout, VideoSink,
    VideoStream,
};
use panespan_core::frame_geometry::{FrameDecision, FrameGeometry, Geometry, IdleDecision};
use panespan_core::hevc::{convert, split_annex_b};
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use windows::core::{factory, IUnknown, Interface, GUID};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
    DXGI_ADAPTER_FLAG_SOFTWARE,
};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CoIncrementMTAUsage, CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

type Res<T> = windows::core::Result<T>;
const INPUT_RING: usize = 8;
const CAPTURE_START_TIMEOUT: Duration = Duration::from_secs(25);
const THUMBNAIL_DEADLINE: Duration = Duration::from_secs(2);
const MAX_THUMBNAIL_RAW_BYTES: usize = 256 * 1024 * 1024;

struct Control {
    heartbeat: std::sync::Mutex<Instant>,
    stop: AtomicBool,
    blank: AtomicBool,
    keyframe: AtomicBool,
    width: AtomicU32,
    height: AtomicU32,
}

struct Handle {
    control: Arc<Control>,
    worker: crate::platform::capture_worker::Worker,
}

impl VideoStream for Handle {
    fn stopped(&self) -> bool {
        self.worker.stopped()
            || self
                .control
                .heartbeat
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .elapsed()
                > CAPTURE_START_TIMEOUT
    }
    fn request_keyframe(&self) {
        self.control.keyframe.store(true, Ordering::SeqCst);
    }
    fn set_blank(&self, blank: bool) {
        self.control.blank.store(blank, Ordering::SeqCst);
        self.control.keyframe.store(true, Ordering::SeqCst);
    }
    fn size(&self) -> (u32, u32) {
        (
            self.control.width.load(Ordering::SeqCst),
            self.control.height.load(Ordering::SeqCst),
        )
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::SeqCst);
    }
}

pub(super) enum CaptureMode {
    Hardware { fps: u32, bitrate: u32 },
}

pub(super) fn start(
    mode: CaptureMode,
    scale: u32,
    sink: Arc<GuardedSink>,
) -> Result<Box<dyn VideoStream>, String> {
    let control = Arc::new(Control {
        heartbeat: std::sync::Mutex::new(Instant::now()),
        stop: AtomicBool::new(false),
        blank: AtomicBool::new(false),
        keyframe: AtomicBool::new(true),
        width: AtomicU32::new(0),
        height: AtomicU32::new(0),
    });
    let (ready, started) = mpsc::channel();
    let c = control.clone();

    let wait_sink = sink.clone();
    let worker = capture_slot().spawn_until(
        crate::platform::capture_worker::RETIRE_TIMEOUT,
        move || !wait_sink.is_finished(),
        move |cancel| {
            sink.revoke_with(cancel);
            let run_result = run(mode, scale, Arc::clone(&sink), &c, &ready);
            if let Err(text) = &run_result {
                if ready.send(Err(text.clone())).is_ok() {
                    return;
                }
            }
            let latched = sink.take_failure();
            if let Some(line) = capture_diag::format_post_startup_exit(
                sink.target_kind(),
                latched.as_ref(),
                run_result.as_ref().err().map(String::as_str),
                sink.inner_stop_reason(),
                c.stop.load(Ordering::SeqCst),
                sink.revoked(),
            ) {
                eprintln!("{line}");
            }
        },
    )?;
    if let Err(e) = worker.wait_ready(&started, CAPTURE_START_TIMEOUT) {
        control.stop.store(true, Ordering::SeqCst);
        return Err(e);
    }
    Ok(Box::new(Handle { control, worker }))
}

fn capture_slot() -> &'static Arc<crate::platform::capture_worker::Slot> {
    static SLOT: std::sync::OnceLock<Arc<crate::platform::capture_worker::Slot>> =
        std::sync::OnceLock::new();
    SLOT.get_or_init(|| Arc::new(crate::platform::capture_worker::Slot::default()))
}

fn even(v: i32) -> u32 {
    (v.max(2) as u32) & !1
}

struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,

    luid: Option<u64>,
}

fn luid_u64(l: LUID) -> u64 {
    (u64::from(l.HighPart as u32) << 32) | u64::from(l.LowPart)
}

fn hevc_encoder_for(luid: u64) -> bool {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_HEVC,
        };
        let Ok(attrs) = adapter_attributes(luid) else {
            return false;
        };
        let (mut list, mut count) = (std::ptr::null_mut(), 0u32);
        let ok = MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &attrs,
            &mut list,
            &mut count,
        )
        .is_ok();
        if !list.is_null() {
            let all = std::slice::from_raw_parts_mut(list, count as usize);
            for a in all.iter_mut() {
                drop(a.take());
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
        }
        ok && count > 0
    }
}

fn adapter_attributes(luid: u64) -> Res<IMFAttributes> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs: IMFAttributes = attrs.ok_or_else(windows::core::Error::empty)?;
        let l = LUID {
            LowPart: luid as u32,
            HighPart: (luid >> 32) as i32,
        };
        let bytes =
            std::slice::from_raw_parts(&l as *const LUID as *const u8, std::mem::size_of::<LUID>());
        attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, bytes)?;
        Ok(attrs)
    }
}

fn adapters() -> Vec<(IDXGIAdapter1, crate::platform::encoder_adapter::Candidate)> {
    let mut found = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return found;
        };
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            let luid = luid_u64(desc.AdapterLuid);
            let software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
            let candidate = crate::platform::encoder_adapter::Candidate {
                luid,
                software,
                has_hevc_encoder: !software && hevc_encoder_for(luid),
            };
            found.push((adapter, candidate));
        }
    }
    found
}

fn gpu() -> Res<Gpu> {
    let all = adapters();
    let candidates: Vec<_> = all.iter().map(|(_, c)| *c).collect();
    match crate::platform::encoder_adapter::pick(&candidates) {
        Some(i) => gpu_on(Some(&all[i].0), Some(candidates[i].luid)),
        None => gpu_on(None, None),
    }
}

fn gpu_on(adapter: Option<&IDXGIAdapter1>, luid: Option<u64>) -> Res<Gpu> {
    let (mut device, mut context) = (None, None);
    unsafe {
        match adapter {
            Some(a) => D3D11CreateDevice(
                &a.cast::<IDXGIAdapter>()?,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            ),
            None => D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            ),
        }
        .map_err(|e| step("graphics device", e))?;
        let device: ID3D11Device = device.ok_or_else(windows::core::Error::empty)?;
        let context: ID3D11DeviceContext = context.ok_or_else(windows::core::Error::empty)?;

        let _ = context
            .cast::<ID3D11Multithread>()?
            .SetMultithreadProtected(true);
        let dxgi: IDXGIDevice = device.cast()?;
        let winrt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
        Ok(Gpu {
            device,
            context,
            winrt,
            luid,
        })
    }
}

fn step(what: &str, e: windows::core::Error) -> windows::core::Error {
    windows::core::Error::new(
        e.code(),
        crate::platform::encoder_adapter::step_message(what, &e.message()),
    )
}

fn thumbnail_pixels(
    gpu: &Gpu,
    captured: &ID3D11Texture2D,
    width: u32,
    height: u32,
) -> Res<(u32, Vec<u8>)> {
    let mut captured_desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { captured.GetDesc(&mut captured_desc) };
    if !capture_texture_copy_compatible(
        width,
        height,
        CaptureTextureLayout {
            width: captured_desc.Width,
            height: captured_desc.Height,
            mip_levels: captured_desc.MipLevels,
            array_size: captured_desc.ArraySize,
            bgra: captured_desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM,
            sample_count: captured_desc.SampleDesc.Count,
            sample_quality: captured_desc.SampleDesc.Quality,
        },
    ) {
        return Err(windows::core::Error::new(
            E_INVALIDARG,
            "captured texture is incompatible with thumbnail copy",
        ));
    }
    let stride = width
        .checked_mul(4)
        .ok_or_else(windows::core::Error::empty)?;
    let len = usize::try_from(stride)
        .ok()
        .and_then(|stride| stride.checked_mul(height as usize))
        .filter(|len| *len <= MAX_THUMBNAIL_RAW_BYTES)
        .ok_or_else(|| {
            windows::core::Error::new(E_INVALIDARG, "captured thumbnail is too large")
        })?;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging = None;
    unsafe {
        gpu.device
            .CreateTexture2D(&desc, None, Some(&mut staging))?
    };
    let staging = staging.ok_or_else(windows::core::Error::empty)?;
    let region = D3D11_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: width,
        bottom: height,
        back: 1,
    };
    unsafe {
        gpu.context
            .CopySubresourceRegion(&staging, 0, 0, 0, 0, captured, 0, Some(&region))
    };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        gpu.context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?
    };
    let copied = (|| {
        if mapped.pData.is_null() || mapped.RowPitch < stride {
            return Err(windows::core::Error::empty());
        }
        let mut pixels = vec![0u8; len];
        for row in 0..height as usize {
            let source = unsafe {
                std::slice::from_raw_parts(
                    mapped
                        .pData
                        .cast::<u8>()
                        .add(row * mapped.RowPitch as usize),
                    stride as usize,
                )
            };
            pixels[row * stride as usize..(row + 1) * stride as usize].copy_from_slice(source);
        }
        Ok((stride, pixels))
    })();
    unsafe { gpu.context.Unmap(&staging, 0) };
    copied
}

pub(super) fn thumbnail(guard: Arc<ThumbnailGuard>) -> Result<Option<Vec<u8>>, String> {
    with_com_runtime(|| thumbnail_com(&guard))
}

fn thumbnail_com(guard: &ThumbnailGuard) -> Res<Option<Vec<u8>>> {
    if !guard.allowed() {
        return Ok(None);
    }
    if !GraphicsCaptureSession::IsSupported()? {
        return Err(windows::core::Error::new(
            E_NOTIMPL,
            "Windows Graphics Capture is not available",
        ));
    }

    let gpu = gpu_on(None, None)?;
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item = checked_capture_step(
        &guard.stop,
        || guard.allowed(),
        || windows::core::Error::new(E_ACCESSDENIED, "window unavailable"),
        || unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(guard.window.handle()) },
    )?;
    let size = item.Size()?;
    if size.Width <= 0 || size.Height <= 0 || !guard.allowed() {
        return Ok(None);
    }
    let mut encoded = None;
    let deadline = Instant::now() + THUMBNAIL_DEADLINE;
    with_capture_session(
        CaptureTargetKind::Window(guard.window.binding.id),
        &gpu,
        &item,
        size,
        |pool, session| {
            session.SetIsCursorCaptureEnabled(false)?;
            let _ = session.SetIsBorderRequired(false);
            if !guard.allowed() {
                return Ok(());
            }
            checked_capture_step(
                &guard.stop,
                || guard.allowed(),
                || windows::core::Error::new(E_ACCESSDENIED, "window unavailable"),
                || session.StartCapture(),
            )?;
            while Instant::now() < deadline {
                if !guard.allowed() {
                    return Ok(());
                }
                let Some(frame) = pool.TryGetNextFrame().ok() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                if !guard.allowed() {
                    return Ok(());
                }
                let content = frame.ContentSize()?;
                if content.Width <= 0 || content.Height <= 0 {
                    return Ok(());
                }
                let surface = frame.Surface()?;
                let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
                let captured: ID3D11Texture2D = unsafe { access.GetInterface()? };
                let (stride, pixels) =
                    thumbnail_pixels(&gpu, &captured, content.Width as u32, content.Height as u32)?;
                if !guard.allowed() {
                    return Ok(());
                }
                let jpeg =
                    images::bgra_jpeg(content.Width as u32, content.Height as u32, stride, &pixels)
                        .map_err(|text| windows::core::Error::new(E_FAIL, text))?;
                if guard.allowed() {
                    encoded = Some(jpeg);
                }
                return Ok(());
            }
            Ok(())
        },
    )?;
    if guard.allowed() {
        Ok(encoded)
    } else {
        Ok(None)
    }
}

fn texture(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
    bind: D3D11_BIND_FLAG,
) -> Res<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut t))? };
    t.ok_or_else(windows::core::Error::empty)
}

struct Converter {
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

impl Converter {
    fn new(gpu: &Gpu, w: u32, h: u32, out_w: u32, out_h: u32, fps: u32) -> Res<Converter> {
        let video: ID3D11VideoDevice = gpu.device.cast()?;
        let context: ID3D11VideoContext = gpu.context.cast()?;
        let rate = DXGI_RATIONAL {
            Numerator: fps,
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: w,
            InputHeight: h,
            OutputFrameRate: rate,
            OutputWidth: out_w,
            OutputHeight: out_h,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        unsafe {
            let enumerator = video.CreateVideoProcessorEnumerator(&desc)?;
            let processor = video.CreateVideoProcessor(&enumerator, 0)?;

            let input = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let output = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | (1 << 4),
            };
            context.VideoProcessorSetStreamColorSpace(&processor, 0, &input);
            context.VideoProcessorSetOutputColorSpace(&processor, &output);
            context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            let source = RECT {
                left: 0,
                top: 0,
                right: w as i32,
                bottom: h as i32,
            };
            let dest = RECT {
                left: 0,
                top: 0,
                right: out_w as i32,
                bottom: out_h as i32,
            };
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&source));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dest));
            context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dest));
            Ok(Converter {
                video,
                context,
                enumerator,
                processor,
            })
        }
    }

    fn convert(&self, from: &ID3D11Texture2D, to: &ID3D11Texture2D) -> Res<()> {
        unsafe {
            let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let (mut iv, mut ov) = (None, None);
            self.video.CreateVideoProcessorInputView(
                from,
                &self.enumerator,
                &input_desc,
                Some(&mut iv),
            )?;
            self.video.CreateVideoProcessorOutputView(
                to,
                &self.enumerator,
                &output_desc,
                Some(&mut ov),
            )?;
            let ov = ov.ok_or_else(windows::core::Error::empty)?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(iv),
                ..Default::default()
            };
            let result = self.context.VideoProcessorBlt(
                &self.processor,
                &ov,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result
        }
    }
}

struct Encoder {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: ICodecAPI,
    _manager: IMFDXGIDeviceManager,
    input_id: u32,
    output_id: u32,
    can_take: u32,
    header: Option<Vec<Vec<u8>>>,
    blank_at: HashMap<i64, bool>,
    frame_time: i64,
}

fn variant(value: u32, boolean: bool) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        if boolean {
            inner.vt = VT_BOOL;
            inner.Anonymous.boolVal =
                windows::Win32::Foundation::VARIANT_BOOL(if value != 0 { -1 } else { 0 });
        } else {
            inner.vt = VT_UI4;
            inner.Anonymous.ulVal = value;
        }
    }
    v
}

fn set_codec(codec: &ICodecAPI, what: &GUID, value: u32, name: &str, required: bool) -> Res<()> {
    let boolean = *what == CODECAPI_AVLowLatencyMode;
    let result = unsafe { codec.SetValue(what, &variant(value, boolean)) };
    if let Err(e) = &result {
        eprintln!("Encoder setting {name} not applied: {e}");
        if required {
            return result;
        }
    }
    Ok(())
}

impl Encoder {
    fn new(gpu: &Gpu, w: u32, h: u32, fps: u32, bitrate: u32) -> Res<Encoder> {
        unsafe {
            let input = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_NV12,
            };
            let output = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_HEVC,
            };
            let (mut list, mut count) = (std::ptr::null_mut(), 0u32);

            match gpu.luid {
                Some(luid) => MFTEnum2(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                    Some(&input),
                    Some(&output),
                    &adapter_attributes(luid).map_err(|e| step("encoder: adapter", e))?,
                    &mut list,
                    &mut count,
                ),
                None => MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                    Some(&input),
                    Some(&output),
                    &mut list,
                    &mut count,
                ),
            }
            .map_err(|e| step("encoder: find", e))?;
            if count == 0 || list.is_null() {
                return Err(windows::core::Error::new(
                    MF_E_TOPO_CODEC_NOT_FOUND,
                    "this GPU has no hardware HEVC encoder",
                ));
            }
            let activates = std::slice::from_raw_parts_mut(list, count as usize);
            let made = activates[0]
                .as_ref()
                .ok_or_else(windows::core::Error::empty)
                .and_then(|a| a.ActivateObject::<IMFTransform>());
            for a in activates.iter_mut() {
                drop(a.take());
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
            let transform = made.map_err(|e| step("encoder: start", e))?;

            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;

            let (mut token, mut manager) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.ok_or_else(windows::core::Error::empty)?;
            manager.ResetDevice(&gpu.device, token)?;
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .map_err(|e| step("encoder: graphics device", e))?;

            let (mut input_id, mut output_id) = (0u32, 0u32);
            if transform
                .GetStreamIDs(
                    std::slice::from_mut(&mut input_id),
                    std::slice::from_mut(&mut output_id),
                )
                .is_err()
            {
                input_id = 0;
                output_id = 0;
            }

            if let Ok(early) = transform.cast::<ICodecAPI>() {
                let _ = early.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &variant(0, false));
            }

            let size = (u64::from(w) << 32) | u64::from(h);
            let rate = (u64::from(fps) << 32) | 1;
            let out_type = MFCreateMediaType()?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_HEVC)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH265VProfile_Main_420_8.0 as u32)?;
            out_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            out_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            out_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            out_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            transform
                .SetOutputType(output_id, &out_type, 0)
                .map_err(|e| step("encoder: output type", e))?;

            let in_type = MFCreateMediaType()?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            transform
                .SetInputType(input_id, &in_type, 0)
                .map_err(|e| step("encoder: input type", e))?;

            let codec: ICodecAPI = transform.cast()?;
            set_codec(
                &codec,
                &CODECAPI_AVEncCommonRateControlMode,
                eAVEncCommonRateControlMode_CBR.0 as u32,
                "CBR",
                false,
            )?;
            set_codec(
                &codec,
                &CODECAPI_AVEncCommonMeanBitRate,
                bitrate,
                "bitrate",
                true,
            )?;
            set_codec(&codec, &CODECAPI_AVLowLatencyMode, 1, "low latency", false)?;
            set_codec(&codec, &CODECAPI_AVEncMPVGOPSize, fps * 2, "GOP", false)?;

            set_codec(
                &codec,
                &CODECAPI_AVEncMPVDefaultBPictureCount,
                0,
                "no B-frames",
                true,
            )?;

            let events: IMFMediaEventGenerator = transform.cast()?;
            transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|e| step("encoder: begin streaming", e))?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let mut encoder = Encoder {
                transform,
                events,
                codec,
                _manager: manager,
                input_id,
                output_id,
                can_take: 0,
                header: None,
                blank_at: HashMap::new(),
                frame_time: 0,
            };
            encoder.read_header();
            Ok(encoder)
        }
    }

    fn read_header(&mut self) {
        unsafe {
            let Ok(t) = self.transform.GetOutputCurrentType(self.output_id) else {
                return;
            };
            let Ok(size) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
                return;
            };
            let mut blob = vec![0u8; size as usize];
            if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None)
                .is_ok()
            {
                let nals: Vec<Vec<u8>> = split_annex_b(&blob).iter().map(|n| n.to_vec()).collect();
                if nals.len() >= 3 {
                    self.header = Some(nals);
                }
            }
        }
    }

    fn pump(&mut self, sink: &dyn VideoSink) -> Res<()> {
        loop {
            let event = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(e),
            };
            let kind = unsafe { event.GetType()? };
            if kind == METransformNeedInput.0 as u32 {
                self.can_take += 1;
            } else if kind == METransformHaveOutput.0 as u32 {
                self.output(sink)?;
            }
        }
    }

    fn output(&mut self, sink: &dyn VideoSink) -> Res<()> {
        unsafe {
            let mut buffer = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.output_id,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            };
            let mut status = 0;
            let result =
                self.transform
                    .ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut status);
            let sample = ManuallyDrop::take(&mut buffer.pSample);
            drop(ManuallyDrop::take(&mut buffer.pEvents));
            if let Err(e) = result {
                if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                    let t = self.transform.GetOutputAvailableType(self.output_id, 0)?;
                    self.transform.SetOutputType(self.output_id, &t, 0)?;
                    self.read_header();
                    return Ok(());
                }
                return Err(e);
            }
            let Some(sample) = sample else { return Ok(()) };
            let time = sample.GetSampleTime().unwrap_or(-1);
            let blank = self.blank_at.remove(&time).unwrap_or(false);
            self.blank_at.retain(|t, _| *t > time);
            let media = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut len) = (std::ptr::null_mut(), 0u32);
            media.Lock(&mut data, None, Some(&mut len))?;
            let mut unit = convert(std::slice::from_raw_parts(data, len as usize));
            media.Unlock()?;
            if unit.payload.is_empty() {
                return Ok(());
            }
            if unit.is_keyframe && unit.parameter_sets.is_none() {
                unit.parameter_sets = self.header.clone();
            }
            sink.frame(unit, blank);
            Ok(())
        }
    }

    fn encode(
        &mut self,
        nv12: &ID3D11Texture2D,
        fps: u32,
        key: bool,
        blank: bool,
        sink: &dyn VideoSink,
    ) -> Res<bool> {
        self.pump(sink)?;
        let deadline = Instant::now() + Duration::from_millis(if key { 100 } else { 4 });
        while self.can_take == 0 {
            if Instant::now() > deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(1));
            self.pump(sink)?;
        }
        unsafe {
            if key {
                set_codec(
                    &self.codec,
                    &CODECAPI_AVEncVideoForceKeyFrame,
                    1,
                    "keyframe",
                    false,
                )?;
            }
            let surface: IUnknown = nv12.cast()?;
            let media = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &surface, 0, false)?;
            let two_d: IMF2DBuffer = media.cast()?;
            media.SetCurrentLength(two_d.GetContiguousLength()?)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&media)?;
            let duration = 10_000_000 / i64::from(fps);
            self.frame_time += duration;
            sample.SetSampleTime(self.frame_time)?;
            sample.SetSampleDuration(duration)?;
            self.blank_at.insert(self.frame_time, blank);
            self.can_take -= 1;
            self.transform.ProcessInput(self.input_id, &sample, 0)?;
        }
        Ok(true)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

struct Sized_ {
    w: u32,
    h: u32,
    encoder: Encoder,
    converter: Converter,
    ring: Vec<ID3D11Texture2D>,
    next: usize,

    last: ID3D11Texture2D,
    has_last: bool,
    black: ID3D11Texture2D,
}

impl Sized_ {
    fn new(
        gpu: &Gpu,
        source_w: u32,
        source_h: u32,
        dpi: u32,
        scale: u32,
        fps: u32,
        bitrate: u32,
    ) -> Res<Sized_> {
        let (w, h) = panespan_core::quality_policy::Quality {
            bitrate: 15_000_000,
            scale,
        }
        .dimensions(source_w, source_h, dpi)
        .ok_or_else(windows::core::Error::empty)?;
        let encoder = Encoder::new(gpu, w, h, fps, bitrate)?;
        let converter = Converter::new(gpu, source_w, source_h, w, h, fps)?;
        let bind = D3D11_BIND_FLAG(D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0);
        let ring = (0..INPUT_RING)
            .map(|_| texture(&gpu.device, w, h, DXGI_FORMAT_NV12, bind))
            .collect::<Res<Vec<_>>>()?;
        let shader = D3D11_BIND_FLAG(D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0);
        let last = texture(
            &gpu.device,
            source_w,
            source_h,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            shader,
        )?;
        let black = texture(
            &gpu.device,
            source_w,
            source_h,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            shader,
        )?;
        unsafe {
            let mut rtv = None;
            gpu.device
                .CreateRenderTargetView(&black, None, Some(&mut rtv))?;
            gpu.context.ClearRenderTargetView(
                &rtv.ok_or_else(windows::core::Error::empty)?,
                &[0.0, 0.0, 0.0, 1.0],
            );
        }
        Ok(Sized_ {
            w,
            h,
            encoder,
            converter,
            ring,
            next: 0,
            last,
            has_last: false,
            black,
        })
    }

    fn push(
        &mut self,
        from: &ID3D11Texture2D,
        fps: u32,
        key: bool,
        blank: bool,
        sink: &dyn VideoSink,
    ) -> Res<bool> {
        let target = self.ring[self.next].clone();
        self.next = (self.next + 1) % self.ring.len();
        self.converter.convert(from, &target)?;
        self.encoder.encode(&target, fps, key, blank, sink)
    }
}

mod capture_lifecycle {
    use super::*;

    struct Cleanup<F: FnOnce() -> Res<()>>(Option<F>);

    impl<F: FnOnce() -> Res<()>> Cleanup<F> {
        fn finish(&mut self) -> Res<()> {
            self.0.take().map_or(Ok(()), |close| close())
        }
    }

    impl<F: FnOnce() -> Res<()>> Drop for Cleanup<F> {
        fn drop(&mut self) {
            let _ = self.finish();
        }
    }

    fn with_cleanup(close: impl FnOnce() -> Res<()>, work: impl FnOnce() -> Res<()>) -> Res<()> {
        let mut cleanup = Cleanup(Some(close));
        let result = work();

        result.and(cleanup.finish())
    }

    fn pin_mta() -> Res<()> {
        static PINNED: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
        let mut pinned = PINNED.lock().unwrap_or_else(|e| e.into_inner());
        if !*pinned {
            let _cookie = unsafe { CoIncrementMTAUsage() }?;
            *pinned = true;
        }
        Ok(())
    }

    pub(super) fn with_com_runtime<T>(work: impl FnOnce() -> Res<T>) -> Result<T, String> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.map_err(|e| {
            capture_diag::format_winrt_call(
                None,
                CaptureStep::ComInit,
                e.code().0 as u32,
                &e.message(),
            )
        })?;

        let _apartment = Cleanup(Some(|| {
            unsafe { CoUninitialize() };
            Ok(())
        }));
        pin_mta().map_err(|e| {
            capture_diag::format_winrt_call(
                None,
                CaptureStep::MtaPin,
                e.code().0 as u32,
                &e.message(),
            )
        })?;

        work().map_err(|e| e.to_string())
    }

    pub(super) fn with_media_runtime(capture: impl FnOnce() -> Res<()>) -> Result<(), String> {
        with_com_runtime(|| {
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(|e| {
                windows::core::Error::new(
                    e.code(),
                    capture_diag::format_winrt_call(
                        None,
                        CaptureStep::MediaFoundationStartup,
                        e.code().0 as u32,
                        &e.message(),
                    ),
                )
            })?;
            with_cleanup(|| unsafe { MFShutdown() }, capture)
        })
    }

    pub(super) fn with_capture_session(
        target: CaptureTargetKind,
        gpu: &Gpu,
        item: &GraphicsCaptureItem,
        size: SizeInt32,
        capture: impl FnOnce(&Direct3D11CaptureFramePool, &GraphicsCaptureSession) -> Res<()>,
    ) -> Res<()> {
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &gpu.winrt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .map_err(|e| diag_err(target, CaptureStep::FramePoolCreate, e))?;
        with_cleanup(
            || pool.Close(),
            || {
                let session = pool
                    .CreateCaptureSession(item)
                    .map_err(|e| diag_err(target, CaptureStep::CaptureSessionCreate, e))?;
                with_cleanup(|| session.Close(), || capture(&pool, &session))
            },
        )
    }
}

use capture_lifecycle::{with_capture_session, with_com_runtime, with_media_runtime};

fn diag_err(
    target: CaptureTargetKind,
    step: CaptureStep,
    e: windows::core::Error,
) -> windows::core::Error {
    let code = e.code();
    windows::core::Error::new(
        code,
        capture_diag::format_winrt_call(Some(target), step, code.0 as u32, &e.message()),
    )
}

fn failure_err(failure: &CaptureFailure) -> windows::core::Error {
    let code = failure
        .hresult()
        .map(|hr| windows::core::HRESULT(hr as i32))
        .unwrap_or(E_ACCESSDENIED);
    windows::core::Error::new(code, failure.format_line())
}

fn run(
    mode: CaptureMode,
    scale: u32,
    sink: Arc<GuardedSink>,
    control: &Control,
    ready: &mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    with_media_runtime(|| match mode {
        CaptureMode::Hardware { fps, bitrate } => {
            capture_loop(fps, bitrate, scale, &sink, control, ready)
        }
    })
}

fn create_capture_item(sink: &GuardedSink, control: &Control) -> Res<GraphicsCaptureItem> {
    let target = sink.target_kind();
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|e| diag_err(target, CaptureStep::InteropFactory, e))?;
    if let Some(window) = sink.window_handle() {
        return checked_step(
            CaptureStep::BeforeCreateForWindow,
            CaptureStep::CreateForWindow,
            CaptureStep::AfterCreateForWindow,
            |step| {
                sink.check_target(step, None, control.stop.load(Ordering::SeqCst))
                    .map_err(|f| {
                        sink.finished();
                        failure_err(&f)
                    })
            },
            |step, e| diag_err(target, step, e),
            |()| unsafe { interop.CreateForWindow(window) },
        );
    }
    checked_step(
        CaptureStep::BeforeCreateForMonitor,
        CaptureStep::CreateForMonitor,
        CaptureStep::AfterCreateForMonitor,
        |step| {
            sink.check_monitor_binding(step, control.stop.load(Ordering::SeqCst))
                .map_err(|f| {
                    sink.finished();
                    failure_err(&f)
                })
        },
        |step, e| diag_err(target, step, e),
        |monitor| unsafe { interop.CreateForMonitor(HMONITOR(monitor.hmonitor as *mut _)) },
    )
}

fn start_capture_session(
    item: &GraphicsCaptureItem,
    session: &GraphicsCaptureSession,
    sink: &GuardedSink,
    control: &Control,
) -> Res<()> {
    let target = sink.target_kind();
    checked_step(
        CaptureStep::BeforeStartCapture,
        CaptureStep::StartCapture,
        CaptureStep::AfterStartCapture,
        |step| {
            let item_size = item
                .Size()
                .map(|s| (s.Width, s.Height))
                .map_err(|e| HResultError::new(e.code().0 as u32, e.message()));
            sink.check_monitor_size(step, item_size, control.stop.load(Ordering::SeqCst))
                .map_err(|f| failure_err(&f))
        },
        |step, e| diag_err(target, step, e),
        |()| session.StartCapture(),
    )
}

fn size_of(geometry: Geometry) -> SizeInt32 {
    SizeInt32 {
        Width: geometry.width,
        Height: geometry.height,
    }
}

fn rebuild(
    gpu: &Gpu,
    pool: &Direct3D11CaptureFramePool,
    format: DirectXPixelFormat,
    next: Geometry,
    scale: u32,
    fps: u32,
    bitrate: u32,
) -> Res<Sized_> {
    pool.Recreate(&gpu.winrt, format, 2, size_of(next))?;
    Sized_::new(
        gpu,
        even(next.width),
        even(next.height),
        next.dpi,
        scale,
        fps,
        bitrate,
    )
}

fn capture_loop(
    fps: u32,
    bitrate: u32,
    scale: u32,
    sink: &Arc<GuardedSink>,
    control: &Control,
    ready: &mpsc::Sender<Result<(), String>>,
) -> Res<()> {
    let target = sink.target_kind();
    if !GraphicsCaptureSession::IsSupported()
        .map_err(|e| diag_err(target, CaptureStep::IsSupported, e))?
    {
        return Err(windows::core::Error::new(
            E_NOTIMPL,
            "Windows Graphics Capture is not available",
        ));
    }
    let gpu = gpu().map_err(|e| diag_err(target, CaptureStep::Gpu, e))?;
    let item = create_capture_item(sink, control)?;
    let mut size = item
        .Size()
        .map_err(|e| diag_err(target, CaptureStep::ItemSize, e))?;
    sink.check_monitor_size(
        CaptureStep::AfterItemSize,
        Ok((size.Width, size.Height)),
        control.stop.load(Ordering::SeqCst),
    )
    .map_err(|f| failure_err(&f))?;
    if sink.is_monitor()
        && (even(size.Width) != size.Width as u32 || even(size.Height) != size.Height as u32)
    {
        return Err(windows::core::Error::new(
            E_INVALIDARG,
            CaptureFailure::new(
                target,
                CaptureStep::AfterItemSize,
                CaptureCause::InvalidDimensions {
                    width: size.Width,
                    height: size.Height,
                },
            )
            .format_line(),
        ));
    }
    let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
    with_capture_session(target, &gpu, &item, size, |pool, session| {
        session
            .SetIsCursorCaptureEnabled(false)
            .map_err(|e| diag_err(target, CaptureStep::ConfigureSession, e))?;
        let _ = session.SetIsBorderRequired(false);

        let mut current_dpi = sink.capture_dpi();
        let mut sized = Sized_::new(
            &gpu,
            even(size.Width),
            even(size.Height),
            current_dpi,
            scale,
            fps,
            bitrate,
        )
        .map_err(|e| diag_err(target, CaptureStep::EncoderInit, e))?;
        control.width.store(sized.w, Ordering::SeqCst);
        control.height.store(sized.h, Ordering::SeqCst);
        let mut geometry = FrameGeometry::new(
            Geometry {
                width: size.Width,
                height: size.Height,
                dpi: current_dpi,
            },
            sink.is_monitor(),
        )
        .ok_or_else(|| {
            windows::core::Error::new(
                E_INVALIDARG,
                CaptureFailure::new(
                    target,
                    CaptureStep::GeometryInit,
                    CaptureCause::UnencodableGeometry {
                        width: size.Width,
                        height: size.Height,
                        dpi: current_dpi,
                    },
                )
                .format_line(),
            )
        })?;
        start_capture_session(&item, session, sink, control)?;
        *control.heartbeat.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        let _ = ready.send(Ok(()));

        let interval = Duration::from_secs_f64(1.0 / f64::from(fps));
        let mut last_encode = Instant::now() - interval;
        let mut blank_sent = false;
        let mut first_frame_done = false;
        while !control.stop.load(Ordering::SeqCst) && !sink.is_stopped() {
            *control.heartbeat.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
            sink.check_monitor_size(
                frame_step(!first_frame_done, FrameStepKind::Check),
                Ok((size.Width, size.Height)),
                control.stop.load(Ordering::SeqCst),
            )
            .map_err(|f| failure_err(&f))?;
            sized.encoder.pump(sink.as_ref()).map_err(|e| {
                sink.saved_failure()
                    .map(|f| failure_err(&f))
                    .unwrap_or_else(|| {
                        diag_err(
                            target,
                            frame_step(!first_frame_done, FrameStepKind::Pump),
                            e,
                        )
                    })
            })?;
            sink.check_latched().map_err(|f| failure_err(&f))?;
            let frame = match pool.TryGetNextFrame() {
                Ok(frame) => Some(frame),

                Err(e) if e.code() == windows::core::Error::empty().code() => None,
                Err(e) => {
                    return Err(diag_err(
                        target,
                        frame_step(!first_frame_done, FrameStepKind::Get),
                        e,
                    ))
                }
            };

            if control.blank.load(Ordering::SeqCst) {
                drop(frame);
                sized.has_last = false;
                if !blank_sent || control.keyframe.swap(false, Ordering::SeqCst) {
                    sink.check_monitor_size(
                        frame_step(!first_frame_done, FrameStepKind::BlankCheck),
                        Ok((size.Width, size.Height)),
                        control.stop.load(Ordering::SeqCst),
                    )
                    .map_err(|f| failure_err(&f))?;
                    let black = sized.black.clone();
                    if sized
                        .push(&black, fps, true, true, sink.as_ref())
                        .map_err(|e| {
                            sink.saved_failure()
                                .map(|f| failure_err(&f))
                                .unwrap_or_else(|| {
                                    diag_err(
                                        target,
                                        frame_step(!first_frame_done, FrameStepKind::BlankEncode),
                                        e,
                                    )
                                })
                        })?
                    {
                        sink.check_latched().map_err(|f| failure_err(&f))?;
                        blank_sent = true;
                    }
                    sink.check_latched().map_err(|f| failure_err(&f))?;
                }
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            if blank_sent {
                blank_sent = false;
                control.keyframe.store(true, Ordering::SeqCst);
            }

            let Some(frame) = frame else {
                let requested = control.keyframe.load(Ordering::SeqCst);
                let presence = sink.presence();
                match geometry.on_idle(presence, requested, sized.has_last, Instant::now()) {
                    IdleDecision::Stop => {
                        if let Some(failure) = sink.saved_failure() {
                            return Err(failure_err(&failure));
                        }
                        let step = frame_step(!first_frame_done, FrameStepKind::IdleCheck);
                        if let Err(failure) =
                            sink.check_target(step, None, control.stop.load(Ordering::SeqCst))
                        {
                            return Err(failure_err(&failure));
                        }
                        let failure = sink.latch_failure(CaptureFailure::new(
                            target,
                            step,
                            CaptureCause::GeometryStopped {
                                expected: (size.Width, size.Height, current_dpi),
                                observed: None,
                                presence,
                            },
                        ));
                        return Err(failure_err(&failure));
                    }
                    IdleDecision::Rebuild(next) => {
                        sized = rebuild(&gpu, pool, format, next, scale, fps, bitrate).map_err(
                            |e| {
                                diag_err(
                                    target,
                                    frame_step(!first_frame_done, FrameStepKind::Rebuild),
                                    e,
                                )
                            },
                        )?;
                        size = size_of(next);
                        current_dpi = next.dpi;
                        control.width.store(sized.w, Ordering::SeqCst);
                        control.height.store(sized.h, Ordering::SeqCst);
                        control.keyframe.store(true, Ordering::SeqCst);
                        geometry.rebuilt(next, Instant::now());
                        continue;
                    }
                    IdleDecision::AnswerKeyframeFromLast => {
                        if control.keyframe.swap(false, Ordering::SeqCst) {
                            sink.check_monitor_size(
                                frame_step(!first_frame_done, FrameStepKind::IdleCheck),
                                Ok((size.Width, size.Height)),
                                control.stop.load(Ordering::SeqCst),
                            )
                            .map_err(|f| failure_err(&f))?;
                            let last = sized.last.clone();
                            if !sized
                                .push(&last, fps, true, false, sink.as_ref())
                                .map_err(|e| {
                                    sink.saved_failure()
                                        .map(|f| failure_err(&f))
                                        .unwrap_or_else(|| {
                                            diag_err(
                                                target,
                                                frame_step(
                                                    !first_frame_done,
                                                    FrameStepKind::IdleEncode,
                                                ),
                                                e,
                                            )
                                        })
                                })?
                            {
                                control.keyframe.store(true, Ordering::SeqCst);
                            }
                            sink.check_latched().map_err(|f| failure_err(&f))?;
                        }
                    }
                    IdleDecision::Wait => {}
                }
                std::thread::sleep(Duration::from_millis(1));
                continue;
            };

            let content = frame.ContentSize().map_err(|e| {
                diag_err(
                    target,
                    frame_step(!first_frame_done, FrameStepKind::ContentSize),
                    e,
                )
            })?;
            sink.check_monitor_size(
                frame_step(!first_frame_done, FrameStepKind::ContentCheck),
                Ok((content.Width, content.Height)),
                control.stop.load(Ordering::SeqCst),
            )
            .map_err(|f| failure_err(&f))?;
            let observed = Geometry {
                width: content.Width,
                height: content.Height,
                dpi: sink.capture_dpi(),
            };

            let presence = sink.presence();
            match geometry.on_frame(presence, observed, Instant::now()) {
                FrameDecision::Encode => {}
                FrameDecision::Hold | FrameDecision::Drop => {
                    drop(frame);
                    continue;
                }
                FrameDecision::Rebuild(next) => {
                    drop(frame);
                    sized =
                        rebuild(&gpu, pool, format, next, scale, fps, bitrate).map_err(|e| {
                            diag_err(
                                target,
                                frame_step(!first_frame_done, FrameStepKind::Rebuild),
                                e,
                            )
                        })?;
                    size = size_of(next);
                    current_dpi = next.dpi;
                    control.width.store(sized.w, Ordering::SeqCst);
                    control.height.store(sized.h, Ordering::SeqCst);
                    control.keyframe.store(true, Ordering::SeqCst);
                    geometry.rebuilt(next, Instant::now());
                    continue;
                }
                FrameDecision::Stop => {
                    if sink.is_monitor() {
                        sink.finished();
                    }
                    if let Some(failure) = sink.saved_failure() {
                        return Err(failure_err(&failure));
                    }
                    let failure = sink.latch_failure(CaptureFailure::new(
                        target,
                        frame_step(!first_frame_done, FrameStepKind::Geometry),
                        CaptureCause::GeometryStopped {
                            expected: (size.Width, size.Height, current_dpi),
                            observed: Some((observed.width, observed.height, observed.dpi)),
                            presence,
                        },
                    ));
                    return Err(failure_err(&failure));
                }
            }
            if geometry.take_resumed() {
                control.keyframe.store(true, Ordering::SeqCst);
            }
            if last_encode.elapsed() < interval && !control.keyframe.load(Ordering::SeqCst) {
                continue;
            }
            let surface_step = frame_step(!first_frame_done, FrameStepKind::Surface);
            let surface = frame
                .Surface()
                .map_err(|e| diag_err(target, surface_step, e))?;
            let access: IDirect3DDxgiInterfaceAccess = surface
                .cast()
                .map_err(|e| diag_err(target, surface_step, e))?;
            let captured: ID3D11Texture2D =
                unsafe { access.GetInterface() }.map_err(|e| diag_err(target, surface_step, e))?;
            let region = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,

                right: even(size.Width),
                bottom: even(size.Height),
                back: 1,
            };
            unsafe {
                gpu.context.CopySubresourceRegion(
                    &sized.last,
                    0,
                    0,
                    0,
                    0,
                    &captured,
                    0,
                    Some(&region),
                )
            };
            sized.has_last = true;
            let key = control.keyframe.swap(false, Ordering::SeqCst);
            let last = sized.last.clone();
            if sized
                .push(&last, fps, key, false, sink.as_ref())
                .map_err(|e| {
                    sink.saved_failure()
                        .map(|f| failure_err(&f))
                        .unwrap_or_else(|| {
                            diag_err(
                                target,
                                frame_step(!first_frame_done, FrameStepKind::Encode),
                                e,
                            )
                        })
                })?
            {
                sink.check_latched().map_err(|f| failure_err(&f))?;
                first_frame_done = true;
                last_encode = Instant::now();
            } else {
                sink.check_latched().map_err(|f| failure_err(&f))?;
                if key {
                    control.keyframe.store(true, Ordering::SeqCst);
                }
            }
        }
        if let Some(failure) = sink.saved_failure() {
            return Err(failure_err(&failure));
        }
        if !first_frame_done && !control.stop.load(Ordering::SeqCst) {
            let sink_facts = sink.sink_facts(false);
            let failure = sink.latch_failure(CaptureFailure::new(
                target,
                CaptureStep::FirstFrameCheck,
                capture_diag::diagnose_early_exit(&sink_facts),
            ));
            return Err(failure_err(&failure));
        }
        Ok(())
    })
}
