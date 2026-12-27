use panespan_core::messages::MAX_CATALOG_IMAGE_BYTES;
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::Graphics::Gdi::{HBITMAP, HPALETTE};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream, PROPBAG2,
};
use windows::Win32::System::Com::{
    CoCreateInstance, IStream, CLSCTX_INPROC_SERVER, STATFLAG_NONAME, STATSTG,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Variant::VARIANT;

const THUMBNAIL_WIDTH: u32 = 208;
const THUMBNAIL_HEIGHT: u32 = 132;
const ICON_SIZE: u32 = 64;

fn factory() -> windows::core::Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

fn fitted_size(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    if u64::from(width) * u64::from(max_height) > u64::from(height) * u64::from(max_width) {
        (
            max_width,
            (u64::from(height) * u64::from(max_width) / u64::from(width)).max(1) as u32,
        )
    } else {
        (
            (u64::from(width) * u64::from(max_height) / u64::from(height)).max(1) as u32,
            max_height,
        )
    }
}

unsafe fn stream_bytes(stream: &IStream, cap: usize) -> windows::core::Result<Vec<u8>> {
    let mut stat = STATSTG::default();
    unsafe { stream.Stat(&mut stat, STATFLAG_NONAME)? };
    let len = usize::try_from(stat.cbSize).map_err(|_| windows::core::Error::empty())?;
    if len == 0 || len > cap {
        return Err(windows::core::Error::new(
            windows::Win32::Foundation::E_INVALIDARG,
            "encoded catalog image has an invalid size",
        ));
    }
    let global = unsafe { GetHGlobalFromStream(stream)? };
    if unsafe { GlobalSize(global) } < len {
        return Err(windows::core::Error::empty());
    }
    let pointer = unsafe { GlobalLock(global) };
    if pointer.is_null() {
        return Err(windows::core::Error::from_thread());
    }
    let bytes = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), len) }.to_vec();
    let _ = unsafe { GlobalUnlock(global) };
    Ok(bytes)
}

unsafe fn encode(
    source: &IWICBitmapSource,
    width: u32,
    height: u32,
    container: &windows::core::GUID,
    pixel_format: windows::core::GUID,
    quality: Option<f32>,
    cap: usize,
) -> windows::core::Result<Vec<u8>> {
    let factory = factory()?;
    let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true)? };
    let encoder = unsafe { factory.CreateEncoder(container, std::ptr::null())? };
    unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache)? };
    let (mut frame, mut options) = (None, None);
    unsafe { encoder.CreateNewFrame(&mut frame, &mut options)? };
    let frame = frame.ok_or_else(windows::core::Error::empty)?;
    if let (Some(quality), Some(options)) = (quality, options.as_ref()) {
        let mut name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
        let property = PROPBAG2 {
            pstrName: PWSTR(name.as_mut_ptr()),
            ..Default::default()
        };
        let value = VARIANT::from(quality);
        unsafe { options.Write(1, &property, &value)? };
    }
    unsafe {
        frame.Initialize(options.as_ref())?;
        frame.SetSize(width, height)?;
    }
    let mut pixel_format = pixel_format;
    unsafe { frame.SetPixelFormat(&mut pixel_format)? };
    unsafe {
        frame.WriteSource(source, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        stream_bytes(&stream, cap)
    }
}

pub(super) fn bgra_jpeg(
    width: u32,
    height: u32,
    stride: u32,
    pixels: &[u8],
) -> Result<Vec<u8>, String> {
    if width == 0
        || height == 0
        || stride < width.saturating_mul(4)
        || pixels.len() < stride as usize * height as usize
    {
        return Err("invalid captured thumbnail pixels".into());
    }
    unsafe {
        let factory = factory().map_err(|e| format!("create WIC factory: {e}"))?;
        let bitmap = factory
            .CreateBitmapFromMemory(width, height, &GUID_WICPixelFormat32bppBGRA, stride, pixels)
            .map_err(|e| format!("create WIC thumbnail bitmap: {e}"))?;
        let (scaled_width, scaled_height) =
            fitted_size(width, height, THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT);
        let scaler = factory
            .CreateBitmapScaler()
            .map_err(|e| format!("create WIC thumbnail scaler: {e}"))?;
        scaler
            .Initialize(
                &bitmap,
                scaled_width,
                scaled_height,
                WICBitmapInterpolationModeFant,
            )
            .map_err(|e| format!("scale WIC thumbnail: {e}"))?;
        let source: IWICBitmapSource = scaler
            .cast()
            .map_err(|e| format!("read scaled WIC thumbnail: {e}"))?;
        encode(
            &source,
            scaled_width,
            scaled_height,
            &GUID_ContainerFormatJpeg,
            GUID_WICPixelFormat24bppBGR,
            Some(0.6),
            MAX_CATALOG_IMAGE_BYTES,
        )
        .map_err(|e| format!("encode WIC thumbnail JPEG: {e}"))
    }
}

pub(super) fn bgra_png(
    width: u32,
    height: u32,
    stride: u32,
    pixels: &[u8],
) -> Result<Vec<u8>, String> {
    if width == 0
        || height == 0
        || stride < width.saturating_mul(4)
        || pixels.len() < stride as usize * height as usize
    {
        return Err("invalid cursor pixels".into());
    }
    unsafe {
        let factory = factory().map_err(|e| format!("create WIC factory: {e}"))?;
        let bitmap = factory
            .CreateBitmapFromMemory(width, height, &GUID_WICPixelFormat32bppBGRA, stride, pixels)
            .map_err(|e| format!("create WIC cursor bitmap: {e}"))?;
        let source: IWICBitmapSource = bitmap
            .cast()
            .map_err(|e| format!("read WIC cursor bitmap: {e}"))?;
        encode(
            &source,
            width,
            height,
            &GUID_ContainerFormatPng,
            GUID_WICPixelFormat32bppBGRA,
            None,
            MAX_CATALOG_IMAGE_BYTES,
        )
        .map_err(|e| format!("encode WIC cursor PNG: {e}"))
    }
}

pub(super) fn hbitmap_png(bitmap: HBITMAP) -> Result<Vec<u8>, String> {
    unsafe {
        let factory = factory().map_err(|e| format!("create WIC factory: {e}"))?;
        let bitmap = factory
            .CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), WICBitmapUsePremultipliedAlpha)
            .map_err(|e| format!("read shell icon bitmap: {e}"))?;
        let scaler = factory
            .CreateBitmapScaler()
            .map_err(|e| format!("create WIC icon scaler: {e}"))?;
        scaler
            .Initialize(
                &bitmap,
                ICON_SIZE,
                ICON_SIZE,
                WICBitmapInterpolationModeFant,
            )
            .map_err(|e| format!("scale WIC icon: {e}"))?;
        let source: IWICBitmapSource = scaler
            .cast()
            .map_err(|e| format!("read scaled WIC icon: {e}"))?;
        encode(
            &source,
            ICON_SIZE,
            ICON_SIZE,
            &GUID_ContainerFormatPng,
            GUID_WICPixelFormat32bppBGRA,
            None,
            MAX_CATALOG_IMAGE_BYTES,
        )
        .map_err(|e| format!("encode WIC icon PNG: {e}"))
    }
}

pub(super) fn clipboard_bitmap_png(bitmap: HBITMAP, cap: usize) -> Result<Vec<u8>, String> {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(|e| e.to_string())?;
        let result = (|| -> windows::core::Result<_> {
            let source: IWICBitmapSource = factory()?
                .CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), WICBitmapIgnoreAlpha)?
                .cast()?;
            let (mut width, mut height) = (0, 0);
            source.GetSize(&mut width, &mut height)?;
            if u64::from(width) * u64::from(height) > 16 * 1024 * 1024 {
                return Err(windows::core::Error::empty());
            }
            encode(
                &source,
                width,
                height,
                &GUID_ContainerFormatPng,
                GUID_WICPixelFormat32bppBGRA,
                None,
                cap,
            )
        })();
        CoUninitialize();
        result.map_err(|e| e.to_string())
    }
}
