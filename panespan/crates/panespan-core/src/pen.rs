use serde::{Deserialize, Serialize};
use std::f64::consts::FRAC_PI_2;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PenInput {
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<Vec<PenSample>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PenSample {
    pub x: f64,
    pub y: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub az: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub t: Option<f64>,
}
impl PenInput {
    pub const MAX_SAMPLES: usize = 32;
    pub const GENERATION: u32 = 1;
    pub fn checked(mut self) -> Option<Self> {
        let n = self.samples.as_ref().map_or(0, Vec::len);
        if n > Self::MAX_SAMPLES {
            return None;
        }
        match self.phase.as_str() {
            "leave" => {
                self.samples = None;
                return Some(self);
            }
            "hover" | "down" | "up" if n == 1 => (),
            "move" if n >= 1 => (),
            "cancel" if n <= 1 => (),
            _ => return None,
        }
        for sample in self.samples.iter_mut().flatten() {
            if ![
                Some(sample.x),
                Some(sample.y),
                sample.p,
                sample.alt,
                sample.az,
                sample.t,
            ]
            .into_iter()
            .flatten()
            .all(f64::is_finite)
            {
                return None;
            }
            sample.p = sample.p.map(|p| p.clamp(0., 1.));
            sample.alt = sample.alt.map(|a| a.clamp(0., FRAC_PI_2));
            sample.t = sample.t.map(|t| t.max(0.));
        }
        if n == 0 {
            self.samples = None;
        }
        Some(self)
    }
}
pub fn pressure(p: f64) -> u32 {
    (1024. * p.clamp(0., 1.)).round() as u32
}
#[inline(never)]
fn sin_f64(radians: f64) -> f64 {
    radians.sin()
}

#[inline(never)]
fn cos_f64(radians: f64) -> f64 {
    radians.cos()
}

pub fn tilt(alt: f64, az: f64) -> (i32, i32) {
    let alt = alt.clamp(0., FRAC_PI_2);
    let vertical = sin_f64(alt);
    let horizontal = cos_f64(alt);
    let axis = |direction: f64| {
        if direction.abs() < 1e-15 {
            0
        } else {
            (horizontal * direction)
                .atan2(vertical)
                .to_degrees()
                .round() as i32
        }
    };
    (axis(cos_f64(az)), axis(sin_f64(az)))
}
