use super::images;
use panespan_core::messages::CursorShape;
use std::ffi::c_void;
use std::mem::size_of;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetObjectW, SelectObject, BITMAP,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, DestroyIcon, DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING,
    DI_IMAGE, DI_MASK, DI_NORMAL, HICON, ICONINFO,
};

const MAX_CURSOR_PIXELS: u32 = 512;

struct OwnedIcon(HICON);

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            let _ = unsafe { DestroyIcon(self.0) };
        }
    }
}

struct IconBitmaps {
    color: HBITMAP,
    mask: HBITMAP,
}

impl Drop for IconBitmaps {
    fn drop(&mut self) {
        for bitmap in [self.color, self.mask] {
            if !bitmap.0.is_null() {
                let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
            }
        }
    }
}

struct OwnedDc(HDC);

impl Drop for OwnedDc {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            let _ = unsafe { DeleteDC(self.0) };
        }
    }
}

struct OwnedBitmap(HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.0 .0)) };
        }
    }
}

struct Dib {
    bitmap: OwnedBitmap,
    dc: OwnedDc,
    previous: HGDIOBJ,
    bits: *mut u8,
    len: usize,
}

impl Dib {
    fn new(width: u32, height: u32) -> Result<Self, String> {
        let stride = width.checked_mul(4).ok_or("cursor stride overflow")?;
        let len = usize::try_from(stride)
            .ok()
            .and_then(|value| value.checked_mul(height as usize))
            .ok_or("cursor bitmap overflow")?;
        let dc = OwnedDc(unsafe { CreateCompatibleDC(None) });
        if dc.0 .0.is_null() {
            return Err("create cursor memory DC failed".into());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = OwnedBitmap(
            unsafe { CreateDIBSection(Some(dc.0), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
                .map_err(|e| format!("create cursor DIB: {e}"))?,
        );
        if bits.is_null() {
            return Err("cursor DIB has no pixels".into());
        }
        let previous = unsafe { SelectObject(dc.0, HGDIOBJ(bitmap.0 .0)) };
        if previous.0.is_null() || previous.0 as isize == -1 {
            return Err("select cursor DIB failed".into());
        }
        unsafe { std::ptr::write_bytes(bits, 0, len) };
        Ok(Self {
            bitmap,
            dc,
            previous,
            bits: bits.cast(),
            len,
        })
    }

    fn pixels(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, self.len) }
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.len) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        let _ = unsafe { SelectObject(self.dc.0, self.previous) };
    }
}

fn bitmap_size(bitmap: HBITMAP) -> Result<(u32, u32), String> {
    if bitmap.0.is_null() {
        return Err("cursor bitmap is missing".into());
    }
    let mut value = BITMAP::default();
    let read = unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0),
            size_of::<BITMAP>() as i32,
            Some((&mut value as *mut BITMAP).cast()),
        )
    };
    if read != size_of::<BITMAP>() as i32 || value.bmWidth <= 0 || value.bmHeight <= 0 {
        return Err("cursor bitmap dimensions are invalid".into());
    }
    Ok((value.bmWidth as u32, value.bmHeight as u32))
}

fn checked_cursor_dimensions(
    color: Option<(u32, u32)>,
    mask: Option<(u32, u32)>,
    hotspot: (u32, u32),
) -> Result<(u32, u32), &'static str> {
    let (width, height) = if let Some(color) = color {
        color
    } else {
        let (width, mask_height) = mask.ok_or("monochrome cursor mask is missing")?;
        if mask_height < 2 || mask_height % 2 != 0 {
            return Err("monochrome cursor mask height is invalid");
        }
        (width, mask_height / 2)
    };
    if width == 0 || height == 0 || width > MAX_CURSOR_PIXELS || height > MAX_CURSOR_PIXELS {
        return Err("cursor dimensions are out of bounds");
    }
    if hotspot.0 >= width || hotspot.1 >= height {
        return Err("cursor hotspot is out of bounds");
    }
    Ok((width, height))
}

fn monochrome_bgra(and_set: bool, xor_set: bool) -> [u8; 4] {
    match (and_set, xor_set) {
        (false, false) => [0, 0, 0, 255],
        (false, true) => [255, 255, 255, 255],
        (true, false) => [0, 0, 0, 0],
        (true, true) => [127, 127, 127, 255],
    }
}

fn legacy_color_bgra(mut xor_pixel: [u8; 4], and_set: bool) -> [u8; 4] {
    if and_set && xor_pixel[..3].iter().all(|component| *component == 0) {
        return [0, 0, 0, 0];
    }
    xor_pixel[3] = 255;
    xor_pixel
}

fn straight_bgra(pixel: [u8; 4]) -> [u8; 4] {
    let alpha = u32::from(pixel[3]);
    if alpha == 0 {
        return [0, 0, 0, 0];
    }
    if alpha == 255 {
        return pixel;
    }
    let unpremultiply =
        |component: u8| ((u32::from(component) * 255 + alpha / 2) / alpha).min(255) as u8;
    [
        unpremultiply(pixel[0]),
        unpremultiply(pixel[1]),
        unpremultiply(pixel[2]),
        pixel[3],
    ]
}

fn cursor_dimensions(info: &ICONINFO) -> Result<(u32, u32), String> {
    let color = (!info.hbmColor.0.is_null())
        .then(|| bitmap_size(info.hbmColor))
        .transpose()?;
    let mask = (color.is_none() && !info.hbmMask.0.is_null())
        .then(|| bitmap_size(info.hbmMask))
        .transpose()?;
    checked_cursor_dimensions(color, mask, (info.xHotspot, info.yHotspot)).map_err(str::to_string)
}

fn draw(icon: HICON, width: u32, height: u32, monochrome: bool) -> Result<Vec<u8>, String> {
    if monochrome {
        let and_plane = Dib::new(width, height)?;
        unsafe {
            DrawIconEx(
                and_plane.dc.0,
                0,
                0,
                icon,
                width as i32,
                height as i32,
                0,
                None,
                DI_MASK,
            )
        }
        .map_err(|e| format!("render cursor AND mask: {e}"))?;
        let xor_plane = Dib::new(width, height)?;
        unsafe {
            DrawIconEx(
                xor_plane.dc.0,
                0,
                0,
                icon,
                width as i32,
                height as i32,
                0,
                None,
                DI_IMAGE,
            )
        }
        .map_err(|e| format!("render cursor XOR image: {e}"))?;
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for (and_pixel, xor_pixel) in and_plane
            .pixels()
            .chunks_exact(4)
            .zip(xor_plane.pixels().chunks_exact(4))
        {
            let and_set = and_pixel[..3].iter().all(|component| *component > 127);
            let xor_set = xor_pixel[..3].iter().all(|component| *component > 127);
            pixels.extend_from_slice(&monochrome_bgra(and_set, xor_set));
        }
        return images::bgra_png(width, height, width * 4, &pixels);
    }

    let mut color = Dib::new(width, height)?;
    unsafe {
        DrawIconEx(
            color.dc.0,
            0,
            0,
            icon,
            width as i32,
            height as i32,
            0,
            None,
            DI_NORMAL,
        )
    }
    .map_err(|e| format!("render cursor: {e}"))?;

    if color.pixels().chunks_exact(4).any(|pixel| pixel[3] != 0) {
        for pixel in color.pixels_mut().chunks_exact_mut(4) {
            let straight = straight_bgra([pixel[0], pixel[1], pixel[2], pixel[3]]);
            pixel.copy_from_slice(&straight);
        }
    } else {
        let mask = Dib::new(width, height)?;
        unsafe {
            DrawIconEx(
                mask.dc.0,
                0,
                0,
                icon,
                width as i32,
                height as i32,
                0,
                None,
                DI_MASK,
            )
        }
        .map_err(|e| format!("render cursor mask: {e}"))?;
        let image = Dib::new(width, height)?;
        unsafe {
            DrawIconEx(
                image.dc.0,
                0,
                0,
                icon,
                width as i32,
                height as i32,
                0,
                None,
                DI_IMAGE,
            )
        }
        .map_err(|e| format!("render cursor legacy image: {e}"))?;
        for ((pixel, mask), image) in color
            .pixels_mut()
            .chunks_exact_mut(4)
            .zip(mask.pixels().chunks_exact(4))
            .zip(image.pixels().chunks_exact(4))
        {
            let and_set = mask[..3].iter().all(|component| *component > 127);
            let legacy = legacy_color_bgra([image[0], image[1], image[2], image[3]], and_set);
            pixel.copy_from_slice(&legacy);
        }
    }
    images::bgra_png(width, height, width * 4, color.pixels())
}

pub(super) fn position() -> Result<(i32, i32), String> {
    let mut current = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetCursorInfo(&mut current) }.map_err(|e| format!("read cursor position: {e}"))?;
    Ok((current.ptScreenPos.x, current.ptScreenPos.y))
}

pub(super) fn shape(dpi_x: u32, dpi_y: u32) -> Result<Option<CursorShape>, String> {
    if dpi_x == 0 || dpi_y == 0 {
        return Err("cursor target DPI is invalid".into());
    }
    let mut current = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetCursorInfo(&mut current) }.map_err(|e| format!("read cursor: {e}"))?;
    if current.flags.0 & CURSOR_SHOWING.0 == 0 || current.hCursor.0.is_null() {
        return Ok(None);
    }
    let icon = OwnedIcon(
        unsafe { CopyIcon(HICON(current.hCursor.0)) }.map_err(|e| format!("copy cursor: {e}"))?,
    );
    let mut info = ICONINFO::default();
    unsafe { GetIconInfo(icon.0, &mut info) }.map_err(|e| format!("inspect cursor: {e}"))?;
    let _bitmaps = IconBitmaps {
        color: info.hbmColor,
        mask: info.hbmMask,
    };
    let (width, height) = cursor_dimensions(&info)?;
    let png = draw(icon.0, width, height, info.hbmColor.0.is_null())?;
    let scale_x = 96.0 / dpi_x as f32;
    let scale_y = 96.0 / dpi_y as f32;
    CursorShape::new(
        info.xHotspot as f32 * scale_x,
        info.yHotspot as f32 * scale_y,
        width as f32 * scale_x,
        height as f32 * scale_y,
        png,
    )
    .map(|mut shape| {
        shape.standard = is_standard(current.hCursor);
        Some(shape)
    })
    .ok_or_else(|| "cursor shape is invalid".into())
}

fn is_standard(current: windows::Win32::UI::WindowsAndMessaging::HCURSOR) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::*;
    [
        IDC_ARROW,
        IDC_IBEAM,
        IDC_HAND,
        IDC_WAIT,
        IDC_CROSS,
        IDC_SIZENWSE,
        IDC_SIZENESW,
        IDC_SIZEWE,
        IDC_SIZENS,
        IDC_SIZEALL,
        IDC_NO,
        IDC_APPSTARTING,
        IDC_HELP,
    ]
    .into_iter()
    .any(|id| unsafe { LoadCursorW(None, id) }.is_ok_and(|cursor| cursor == current))
}
