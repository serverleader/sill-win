use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quality {
    pub bitrate: u32,
    pub scale: u32,
}
impl Quality {
    pub fn valid(self) -> bool {
        matches!(
            self.bitrate,
            4_000_000 | 8_000_000 | 15_000_000 | 25_000_000 | 40_000_000 | 80_000_000 | 150_000_000
        ) && matches!(self.scale, 1 | 2)
    }

    pub fn dimensions(self, width: u32, height: u32, dpi: u32) -> Option<(u32, u32)> {
        if !self.valid()
            || !(48..=768).contains(&dpi)
            || !(2..=16384).contains(&width)
            || !(2..=16384).contains(&height)
        {
            return None;
        }
        let side = |pixels: u32| {
            let scaled = (u64::from(pixels) * 96 * u64::from(self.scale) / u64::from(dpi))
                .min(u64::from(pixels)) as u32;
            (scaled & !1).max(2)
        };
        Some((side(width), side(height)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub version: u32,
    pub max_fps: u32,
    pub home: Quality,
    pub away: Quality,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            max_fps: 60,
            home: Quality {
                bitrate: 15_000_000,
                scale: 1,
            },
            away: Quality {
                bitrate: 4_000_000,
                scale: 1,
            },
        }
    }
}
impl Settings {
    pub fn valid(&self) -> bool {
        self.version == 1
            && matches!(self.max_fps, 30 | 60 | 120)
            && self.home.valid()
            && self.away.valid()
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > 4096 {
            return Err("settings too large".into());
        }
        let value: Self = serde_json::from_slice(bytes).map_err(|_| "invalid settings")?;
        if !value.valid() {
            return Err("unsupported settings".into());
        }
        Ok(value)
    }
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        if !self.valid() {
            return Err("unsupported settings".into());
        }
        serde_json::to_vec(self).map_err(|e| e.to_string())
    }

    pub fn for_route(&self, away: bool) -> Quality {
        if away {
            self.away
        } else {
            self.home
        }
    }

    pub fn set_route(&mut self, away: bool, quality: Quality) -> bool {
        if !quality.valid() {
            return false;
        }
        if away {
            self.away = quality;
        } else {
            self.home = quality;
        }
        true
    }
}
