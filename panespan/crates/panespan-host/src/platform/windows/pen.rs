use super::*;
use crate::platform::keyboard::KeyTarget;
use panespan_core::{
    input::InputGate,
    pen::{pressure, tilt, PenInput, PenSample},
};

const PT_PEN: u32 = 3;
const IN_RANGE: u32 = 2;
const IN_CONTACT: u32 = 4;
const FIRST_BUTTON: u32 = 0x10;
const CANCELED: u32 = 0x8000;
const DOWN: u32 = 0x10000;
const UPDATE: u32 = 0x20000;
const UP: u32 = 0x40000;

#[repr(C)]
#[derive(Default, Copy, Clone)]
struct PointerInfo {
    kind: u32,
    id: u32,
    frame: u32,
    flags: u32,
    source: usize,
    target: usize,
    pixel: POINT,
    himetric: POINT,
    raw_pixel: POINT,
    raw_himetric: POINT,
    time: u32,
    history: u32,
    data: i32,
    keys: u32,
    counter: u64,
    button_change: u32,
}
#[repr(C)]
#[derive(Default, Copy, Clone)]
struct PenInfo {
    pointer: PointerInfo,
    flags: u32,
    mask: u32,
    pressure: u32,
    rotation: u32,
    tilt_x: i32,
    tilt_y: i32,
}
#[repr(C)]
union PointerData {
    pen: PenInfo,

    touch: [u64; 18],
}
#[repr(C)]
struct PointerTypeInfo {
    kind: u32,
    data: PointerData,
}
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<PointerInfo>() == 96);
    assert!(size_of::<PenInfo>() == 120);
    assert!(size_of::<PointerTypeInfo>() == 152);
    assert!(std::mem::offset_of!(PointerTypeInfo, data) == 8);
    assert!(std::mem::offset_of!(PenInfo, pressure) == 104);
};

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateSyntheticPointerDevice(kind: u32, count: u32, feedback: u32) -> usize;
    fn InjectSyntheticPointerInput(device: usize, info: *const PointerTypeInfo, count: u32) -> i32;
    fn DestroySyntheticPointerDevice(device: usize);
}

struct Device(usize);
impl Device {
    fn open() -> Option<Self> {
        let h = unsafe { CreateSyntheticPointerDevice(PT_PEN, 1, 1) };
        (h != 0).then(|| Self(h))
    }
    fn inject(&self, pen: PenInfo) -> bool {
        let mut info = PointerTypeInfo {
            kind: PT_PEN,
            data: PointerData { touch: [0; 18] },
        };
        info.data.pen = pen;
        unsafe { InjectSyntheticPointerInput(self.0, &info, 1) != 0 }
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        unsafe { DestroySyntheticPointerDevice(self.0) }
    }
}

fn packet(sample: PenSample, pixel: POINT, flags: u32) -> PenInfo {
    let mut p = PenInfo {
        pointer: PointerInfo {
            kind: PT_PEN,
            id: 1,
            flags,
            pixel,
            ..Default::default()
        },
        ..Default::default()
    };
    if let Some(value) = sample.p {
        p.mask |= 1;
        p.pressure = pressure(value);
    }
    if let Some((alt, az)) = sample.alt.zip(sample.az) {
        p.mask |= 4 | 8;
        (p.tilt_x, p.tilt_y) = tilt(alt, az);
    }
    p
}
struct Stroke {
    device: Device,
    session: Arc<AtomicBool>,
    window: u32,
    last: PenInfo,
    contact: bool,
}
impl Drop for Stroke {
    fn drop(&mut self) {
        if self.contact {
            self.last.pointer.flags = UP | CANCELED;
            self.device.inject(self.last);
        }
    }
}

#[derive(Default)]
pub(super) struct Sink {
    available: std::sync::OnceLock<bool>,
    stroke: Mutex<Option<Stroke>>,
}

impl Sink {
    fn focused(platform: &WindowsPlatform, id: u32) -> bool {
        platform
            .window(id)
            .and_then(window_keys::WindowKeys::new)
            .and_then(|w| w.focus())
            .is_some_and(|(_, inside)| inside)
    }

    pub(super) fn check_focus(&self, platform: &WindowsPlatform, session: &Arc<AtomicBool>) {
        let mut slot = self.stroke.lock().unwrap_or_else(|e| e.into_inner());
        if slot
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(&s.session, session) && !Self::focused(platform, s.window))
        {
            slot.take();
        }
    }

    pub(super) fn available(&self) -> bool {
        *self.available.get_or_init(|| Device::open().is_some())
    }
    pub(super) fn cancel(&self, session: &Arc<AtomicBool>) {
        let mut slot = self.stroke.lock().unwrap_or_else(|e| e.into_inner());
        if slot
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(&s.session, session))
        {
            slot.take();
        }
    }
    pub(super) fn send(
        &self,
        platform: &WindowsPlatform,
        session: &Arc<AtomicBool>,
        id: u32,
        pen: &PenInput,
    ) -> bool {
        let mut slot = self.stroke.lock().unwrap_or_else(|e| e.into_inner());
        if !session.load(Ordering::SeqCst) {
            return false;
        }
        if slot
            .as_ref()
            .is_some_and(|s| !Arc::ptr_eq(&s.session, session) || s.window != id)
        {
            slot.take();
        }
        if matches!(pen.phase.as_str(), "cancel" | "leave") {
            slot.take();
            return true;
        }
        for sample in pen.samples.iter().flatten() {
            let Some(facts) = platform.facts(id) else {
                slot.take();
                return false;
            };
            let point = InputGate::point(facts.rect, sample.x, sample.y);
            if !session.load(Ordering::SeqCst)
                || !Self::focused(platform, id)
                || !facts.foreground
                || InputGate::check(&facts).is_err()
                || !(0.0..=1.).contains(&sample.x)
                || !(0.0..=1.).contains(&sample.y)
                || !platform.hit_test(id).target_at(point.0, point.1)
            {
                slot.take();
                return false;
            }
            let contact = slot.as_ref().is_some_and(|s| s.contact);
            let flags = match (pen.phase.as_str(), contact) {
                ("hover", false) => UPDATE | IN_RANGE,
                ("down", false) => DOWN | IN_RANGE | IN_CONTACT | FIRST_BUTTON,
                ("move", true) => UPDATE | IN_RANGE | IN_CONTACT | FIRST_BUTTON,
                ("up", true) => UP | IN_RANGE,
                _ => {
                    slot.take();
                    return false;
                }
            };

            let x = point
                .0
                .checked_sub(unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) });
            let y = point
                .1
                .checked_sub(unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) });
            let (Some(x), Some(y)) = (x, y) else {
                slot.take();
                return false;
            };
            let p = packet(*sample, POINT { x, y }, flags);
            if slot.is_none() {
                let Some(device) = Device::open() else {
                    return false;
                };
                *slot = Some(Stroke {
                    device,
                    session: session.clone(),
                    window: id,
                    last: p,
                    contact: false,
                });
            }
            let s = slot.as_mut().unwrap();
            if !s.device.inject(p) {
                slot.take();
                return false;
            }
            s.contact = flags & IN_CONTACT != 0;
            s.last = p;
        }
        true
    }
}
