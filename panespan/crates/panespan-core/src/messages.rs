use crate::identity::{b64, Identity};
use crate::input::Rect;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MAX_CATALOG_IMAGE_BYTES: usize = 1 << 20;
pub const MAX_CURSOR_SIDE: f32 = 512.0;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

pub fn encode_thumbnail(window_id: u32, jpeg: &[u8]) -> Option<Vec<u8>> {
    if jpeg.is_empty() || jpeg.len() > MAX_CATALOG_IMAGE_BYTES {
        return None;
    }
    let mut payload = Vec::with_capacity(4 + jpeg.len());
    payload.extend_from_slice(&window_id.to_be_bytes());
    payload.extend_from_slice(jpeg);
    Some(payload)
}

pub fn decode_thumbnail(payload: &[u8]) -> Option<(u32, &[u8])> {
    if payload.len() <= 4 || payload.len() > 4 + MAX_CATALOG_IMAGE_BYTES {
        return None;
    }
    let id = u32::from_be_bytes(payload[..4].try_into().ok()?);
    Some((id, &payload[4..]))
}

pub fn encode_app_icon(bundle_id: &str, png: &[u8]) -> Option<Vec<u8>> {
    let id = bundle_id.as_bytes();
    let id_len = u16::try_from(id.len()).ok()?;
    if id.is_empty() || png.is_empty() || id.len().checked_add(png.len())? > MAX_CATALOG_IMAGE_BYTES
    {
        return None;
    }
    let mut payload = Vec::with_capacity(2 + id.len() + png.len());
    payload.extend_from_slice(&id_len.to_be_bytes());
    payload.extend_from_slice(id);
    payload.extend_from_slice(png);
    Some(payload)
}

pub fn decode_app_icon(payload: &[u8]) -> Option<(&str, &[u8])> {
    if payload.len() <= 2 || payload.len() > 2 + MAX_CATALOG_IMAGE_BYTES {
        return None;
    }
    let id_len = usize::from(u16::from_be_bytes(payload[..2].try_into().ok()?));
    if id_len == 0 || payload.len() <= 2 + id_len {
        return None;
    }
    let id = std::str::from_utf8(&payload[2..2 + id_len]).ok()?;
    Some((id, &payload[2 + id_len..]))
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct MacPointer {
    #[serde(skip_serializing_if = "Option::is_none")]
    x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inside: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seen: Option<i64>,
}

impl MacPointer {
    pub fn from_screen(screen_x: i32, screen_y: i32, frame: Rect, seen: i64) -> Option<Self> {
        if frame.width <= 0 || frame.height <= 0 || seen < 0 {
            return None;
        }
        let right = frame.left.checked_add(frame.width)?;
        let bottom = frame.top.checked_add(frame.height)?;
        let inside = screen_x >= frame.left
            && screen_x < right
            && screen_y >= frame.top
            && screen_y < bottom;
        if !inside {
            return Some(Self {
                x: None,
                y: None,
                inside: Some(false),
                seen: Some(seen),
            });
        }
        let rounded = |value: f64| (value * 10_000.0).round() / 10_000.0;
        Some(Self {
            x: Some(rounded(
                f64::from(screen_x - frame.left) / f64::from(frame.width),
            )),
            y: Some(rounded(
                f64::from(screen_y - frame.top) / f64::from(frame.height),
            )),
            inside: Some(true),
            seen: Some(seen),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CursorShape {
    pub standard: bool,
    hotspot_x: f32,
    hotspot_y: f32,
    width: f32,
    height: f32,
    png: Vec<u8>,
}

impl CursorShape {
    pub fn new(
        hotspot_x: f32,
        hotspot_y: f32,
        width: f32,
        height: f32,
        png: Vec<u8>,
    ) -> Option<Self> {
        if !hotspot_x.is_finite()
            || !hotspot_y.is_finite()
            || !width.is_finite()
            || !height.is_finite()
            || width <= 0.0
            || height <= 0.0
            || width > MAX_CURSOR_SIDE
            || height > MAX_CURSOR_SIDE
            || hotspot_x < 0.0
            || hotspot_y < 0.0
            || hotspot_x >= width
            || hotspot_y >= height
            || png.len() < PNG_SIGNATURE.len()
            || png.len() > MAX_CATALOG_IMAGE_BYTES
            || !png.starts_with(PNG_SIGNATURE)
        {
            return None;
        }
        Some(Self {
            standard: false,
            hotspot_x,
            hotspot_y,
            width,
            height,
            png,
        })
    }

    pub fn hotspot_x(&self) -> f32 {
        self.hotspot_x
    }

    pub fn hotspot_y(&self) -> f32 {
        self.hotspot_y
    }

    pub fn width(&self) -> f32 {
        self.width
    }

    pub fn height(&self) -> f32 {
        self.height
    }

    pub fn png(&self) -> &[u8] {
        &self.png
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut payload = Vec::with_capacity(16 + self.png.len());
        for value in [self.hotspot_x, self.hotspot_y, self.width, self.height] {
            payload.extend_from_slice(&value.to_bits().to_be_bytes());
        }
        payload.extend_from_slice(&self.png);
        payload
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() <= 16 || payload.len() > 16 + MAX_CATALOG_IMAGE_BYTES {
            return None;
        }
        let value = |offset| {
            Some(f32::from_bits(u32::from_be_bytes(
                payload.get(offset..offset + 4)?.try_into().ok()?,
            )))
        };
        Self::new(
            value(0)?,
            value(4)?,
            value(8)?,
            value(12)?,
            payload[16..].to_vec(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    None,
    Window(u32),
    Desktop,
}

impl Source {
    pub fn to_json(self) -> Value {
        match self {
            Source::None => json!({"none": {}}),
            Source::Window(id) => json!({"window": {"_0": id}}),
            Source::Desktop => json!({"desktop": {}}),
        }
    }

    pub fn parse(payload: &[u8]) -> Option<Source> {
        let v: Value = serde_json::from_slice(payload).ok()?;
        let o = v.as_object()?;
        if o.len() != 1 {
            return None;
        }
        if let Some(value) = o.get("none") {
            value.as_object().map(|_| Source::None)
        } else if o.contains_key("desktop") {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct DesktopSelection {
                desktop: serde_json::Map<String, Value>,
            }
            serde_json::from_slice::<DesktopSelection>(payload)
                .ok()?
                .desktop
                .is_empty()
                .then_some(Source::Desktop)
        } else {
            u32::try_from(o.get("window")?.get("_0")?.as_u64()?)
                .ok()
                .map(Source::Window)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WindowEntry {
    pub id: u32,
    pub title: String,
    #[serde(rename = "appName")]
    pub app_name: String,
    #[serde(rename = "bundleID")]
    pub bundle_id: String,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DesktopList {
    pub displays: u32,
    pub display: u32,
    pub names: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AppInfo {
    pub name: String,
    #[serde(rename = "bundleID")]
    pub bundle_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchApp {
    #[serde(rename = "bundleID")]
    pub bundle_id: String,
}

impl LaunchApp {
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let request: Self = serde_json::from_slice(payload).ok()?;
        (!request.bundle_id.is_empty()).then_some(request)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowCommandAction {
    Close,
    Minimize,
    FullScreen,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowCommand {
    pub id: u32,
    pub action: WindowCommandAction,
}

impl WindowCommand {
    pub fn parse(payload: &[u8]) -> Option<Self> {
        serde_json::from_slice(payload).ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Viewport {
    pub width: f64,
    pub height: f64,
    pub scale: Option<f64>,
    pub local_cursor: Option<bool>,
    pub fps: Option<i64>,
}

impl Viewport {
    pub const MIN_SIDE: f64 = 1.0;
    pub const MAX_SIDE: f64 = 16_384.0;
    pub const MIN_SCALE: f64 = 0.25;
    pub const MAX_SCALE: f64 = 4.0;
    pub const MIN_FPS: i64 = 24;
    pub const MAX_FPS: i64 = 60;

    pub fn parse(payload: &[u8]) -> Option<Self> {
        let viewport: Self = serde_json::from_slice(payload).ok()?;
        if !viewport.width.is_finite()
            || !(Self::MIN_SIDE..=Self::MAX_SIDE).contains(&viewport.width)
            || !viewport.height.is_finite()
            || !(Self::MIN_SIDE..=Self::MAX_SIDE).contains(&viewport.height)
            || viewport.scale.is_some_and(|scale| {
                !scale.is_finite() || !(Self::MIN_SCALE..=Self::MAX_SCALE).contains(&scale)
            })
        {
            return None;
        }
        Some(viewport)
    }

    pub fn fit_points(self) -> Option<(f64, f64)> {
        let scale = self.scale?;
        Some((
            (self.width / scale).round().max(1.0),
            (self.height / scale).round().max(1.0),
        ))
    }

    pub fn ends_fit(self, previous: Option<Self>) -> bool {
        previous.is_some_and(|viewport| viewport.scale.is_some()) && self.scale.is_none()
    }

    pub fn effective_fps(self) -> u32 {
        self.fps
            .unwrap_or(Self::MAX_FPS)
            .clamp(Self::MIN_FPS, Self::MAX_FPS) as u32
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientStats {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording: Option<bool>,
    pub fps: i64,
    pub frame_age_ms: i64,
    pub rtt_ms: i64,
    pub device: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_age_max_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_max_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_behind_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_late: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_fps: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_kbps: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_dropped: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_pause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_hz: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overtaken: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_max_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeats: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_skips: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longest_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<i64>,
}

impl ClientStats {
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let mut stats: Self = serde_json::from_slice(payload).ok()?;
        stats.device = safe_label(&stats.device, 64);
        if stats.device.is_empty() {
            stats.device = "Device".into();
        }
        stats.name = stats
            .name
            .as_deref()
            .map(|n| safe_label(n, 64))
            .filter(|n| !n.is_empty());
        stats.note = stats
            .note
            .as_deref()
            .map(|n| safe_label(n, 200))
            .filter(|n| !n.is_empty());
        Some(stats)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockState {
    Unlocked,

    Locked,

    OffConsole,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientHello {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_console_view: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound_rests: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_pick: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_start: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gamepads: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_test: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_focus: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hdr: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_icon: Option<String>,
}

impl ClientHello {
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let v: Value = serde_json::from_slice(payload).ok()?;
        let fields = v.as_object()?;
        let get = |key: &str| fields.get(key).filter(|v| !v.is_null());
        let text = |key: &str| match get(key) {
            Some(v) => v.as_str().map(|s| Some(s.to_string())),
            None => Some(None),
        };

        let integer = |key: &str| match get(key) {
            None => Some(None),
            Some(v) => v
                .as_i64()
                .or_else(|| {
                    v.as_f64()
                        .filter(|n| n.fract() == 0. && n.abs() < i64::MAX as f64)
                        .map(|n| n as i64)
                })
                .map(Some),
        };
        Some(ClientHello {
            protocol: integer("protocol")?,
            off_console_view: integer("offConsoleView")?,
            build: text("build")?,
            files: integer("files")?,
            app_version: text("appVersion")?,
            device: text("device")?,
            audio: match get("audio") {
                Some(list) => Some(
                    list.as_array()?
                        .iter()
                        .map(|codec| codec.as_str().map(str::to_string))
                        .collect::<Option<_>>()?,
                ),
                None => None,
            },
            stats: integer("stats")?,
            sound_rests: integer("soundRests")?,
            camera: integer("camera")?,
            name: text("name")?,
            desktop_pick: integer("desktopPick")?,
            desktop_start: integer("desktopStart")?,
            sync: integer("sync")?,
            gamepads: integer("gamepads")?,
            connection_test: integer("connectionTest")?,
            text_focus: integer("textFocus")?,
            hdr: integer("hdr")?,
            app_icon: text("appIcon")?,
        })
    }

    pub fn admitted(&self, floor: &SillVersion) -> bool {
        self.app_version
            .as_deref()
            .and_then(SillVersion::parse)
            .unwrap_or_default()
            >= *floor
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct SillVersion(Vec<u32>);

impl SillVersion {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let end = text
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(text.len());
        let parts: Vec<&str> = text[..end].trim_end_matches('.').split('.').collect();
        if parts.len() > 8 || parts.iter().any(|p| p.len() > 9) {
            return None;
        }

        let mut numbers = parts
            .iter()
            .map(|p| p.parse().ok())
            .collect::<Option<Vec<u32>>>()?;
        while numbers.last() == Some(&0) {
            numbers.pop();
        }
        Some(SillVersion(numbers))
    }

    pub fn is_zero(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Display for SillVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut parts = self.0.clone();
        parts.resize(parts.len().max(2), 0);
        let parts: Vec<String> = parts.iter().map(u32::to_string).collect();
        f.write_str(&parts.join("."))
    }
}

pub fn update_goodbye(hello: Option<&ClientHello>, floor: &SillVersion, host: &str) -> Vec<u8> {
    let name = safe_label(hello.and_then(|h| h.device.as_deref()).unwrap_or(""), 64);
    let word = ["iPhone", "iPad"]
        .into_iter()
        .find(|word| name.starts_with(word))
        .unwrap_or("device");
    let v = json!({
        "reason": "update",
        "message": format!(
            "Update Sill on your {word} to keep using {host}. It needs version {floor} or later."
        ),
        "minimumVersion": floor.to_string(),
        "reconnect": false,
    });
    serde_json::to_vec(&v).expect("a goodbye encodes")
}

pub fn refused_line(hello: Option<&ClientHello>, endpoint: &str, floor: &SillVersion) -> String {
    let name = safe_label(hello.and_then(|h| h.device.as_deref()).unwrap_or(""), 64);
    let name = if name.is_empty() { endpoint } else { &name };
    let what = match hello {
        None => "an older Sill".to_string(),
        Some(h) => match safe_label(h.app_version.as_deref().unwrap_or(""), 32) {
            v if v.is_empty() => "no version".into(),
            v => format!("Sill {v}"),
        },
    };
    format!("Refused {name} ({what}): needs {floor} or later.")
}

pub fn refused_count_line(n: u64, source: &str, floor: &SillVersion) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("Refused {n} more connection{s} from {source} in the last minute: too old for this Mac (needs {floor} or later).")
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StreamSettings {
    #[serde(rename = "maxFPS")]
    pub max_fps: i64,
    pub bitrate: u64,
    pub capture_scale: f64,
    pub prioritize_speed: bool,
    pub virtual_display: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_wireless: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_audio: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_desktop: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_desktop_apps: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_picture: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HostSettingsChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<i64>,
    #[serde(rename = "maxFPS", skip_serializing_if = "Option::is_none")]
    pub max_fps: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_scale: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prioritize_speed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_display: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_wireless: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_audio: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_desktop: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_desktop_apps: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_picture: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HdrChoice {
    #[default]
    Off,
    Hlg,
    Pq,
}

impl HdrChoice {
    pub const OFFERED: [Self; 2] = [Self::Off, Self::Pq];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "off" => Some(Self::Off),
            "hlg" => Some(Self::Hlg),
            "pq" => Some(Self::Pq),
            _ => None,
        }
    }

    pub fn read(raw: Option<&str>) -> Self {
        raw.and_then(Self::parse).unwrap_or(Self::Off)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Hlg => "hlg",
            Self::Pq => "pq",
        }
    }

    pub fn is_on(self) -> bool {
        self != Self::Off
    }

    pub fn as_offered(self) -> Self {
        if Self::OFFERED.contains(&self) {
            self
        } else {
            Self::Off
        }
    }

    pub fn on_row(self) -> Self {
        if self.is_on() {
            Self::Pq
        } else {
            Self::Off
        }
    }

    pub fn typed(word: &str) -> Option<Self> {
        let choice = match word {
            "sdr" => Some(Self::Off),
            "hdr" => Some(Self::Pq),
            other => Self::parse(other),
        }?;
        Self::OFFERED.contains(&choice).then_some(choice)
    }
}

pub struct HdrWire;

impl HdrWire {
    pub const GENERATION: i64 = 1;

    pub fn device_takes(said: Option<i64>) -> bool {
        said.unwrap_or(0) >= Self::GENERATION
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HdrState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub without: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keeps_up_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<String>>,
}

impl HdrState {
    pub fn runs(&self) -> HdrChoice {
        HdrChoice::read(self.running.as_deref())
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct VirtualDesktopState {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub shown: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matches_device: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MicrophoneState {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codecs: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CameraState {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CursorKind {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standard: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Clipboard {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepts: Option<i64>,
}

impl Clipboard {
    pub const MAX_IMAGE_BYTES: usize = MAX_IMAGE_BYTES;
    pub const AWAY_IMAGE_BYTES: usize = AWAY_IMAGE_BYTES;
    pub fn image_cap(away: bool) -> usize {
        if away {
            Self::AWAY_IMAGE_BYTES
        } else {
            Self::MAX_IMAGE_BYTES
        }
    }
    pub fn image_type(bytes: &[u8]) -> Option<&'static str> {
        image_type(bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HostSettingsState {
    pub settings: StreamSettings,
    pub persistent: bool,
    pub virtual_display_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_display_note: Option<String>,
    pub software_encoder: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answering: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub away: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_paired: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_desktop_state: Option<VirtualDesktopState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_rates: Option<Vec<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub microphone: Option<MicrophoneState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<CameraState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub came_in_on: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr: Option<HdrState>,
}

impl HostSettingsChange {
    pub fn is_empty(&self) -> bool {
        self.max_fps.is_none()
            && self.bitrate.is_none()
            && self.capture_scale.is_none()
            && self.prioritize_speed.is_none()
            && self.virtual_display.is_none()
            && self.direct_wireless.is_none()
            && self.send_audio.is_none()
            && self.virtual_desktop.is_none()
            && self.virtual_desktop_apps.is_none()
            && self.fill_picture.is_none()
            && self.hdr.is_none()
    }
    pub fn applied(&self, settings: &StreamSettings) -> StreamSettings {
        let mut result = settings.clone();
        if let Some(value) = self.max_fps {
            result.max_fps = value;
        }
        if let Some(value) = self.bitrate {
            result.bitrate = value;
        }
        if let Some(value) = self.capture_scale {
            result.capture_scale = value;
        }
        if let Some(value) = self.prioritize_speed {
            result.prioritize_speed = value;
        }
        if let Some(value) = self.virtual_display {
            result.virtual_display = value;
        }
        if let Some(value) = self.direct_wireless {
            result.direct_wireless = Some(value);
        }
        if let Some(value) = self.send_audio {
            result.send_audio = Some(value);
        }
        if let Some(value) = self.virtual_desktop {
            result.virtual_desktop = Some(value);
        }
        if let Some(value) = self.virtual_desktop_apps {
            result.virtual_desktop_apps = Some(value);
        }
        if let Some(value) = self.fill_picture {
            result.fill_picture = Some(value);
        }
        if let Some(ref value) = self.hdr {
            result.hdr = Some(value.clone());
        }
        result
    }
}
impl VirtualDesktopState {
    pub fn size(width_pt: i64, height_pt: i64, scale: i64) -> String {
        format!("{width_pt}x{height_pt}@{scale}")
    }
    pub fn parse_size(size: &str) -> Option<(i64, i64, i64)> {
        let (wh, s) = size.split_once('@')?;
        let (w, h) = wh.split_once('x')?;
        let positive = |v: &str| v.parse::<i64>().ok().filter(|n| *n > 0);
        Some((positive(w)?, positive(h)?, positive(s)?))
    }
}
pub const MAX_IMAGE_BYTES: usize = 8 << 20;
pub const AWAY_IMAGE_BYTES: usize = 2 << 20;
pub fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(PNG_SIGNATURE) {
        Some("public.png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("public.jpeg")
    } else {
        None
    }
}

pub fn window_list(
    host: &str,
    windows: &[WindowEntry],
    active: Source,
    launch_id: &str,
    lock: LockState,
    clipboard: Option<u32>,
    desktop: Option<&DesktopList>,
) -> Vec<u8> {
    window_list_with_capabilities(
        host,
        windows,
        active,
        launch_id,
        lock,
        clipboard,
        desktop,
        WindowCapabilities::default(),
    )
}
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct WindowCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinch: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_repeat: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_virtual: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pencil: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_test: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_dates: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_takes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlock_typing: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dictated_breaks: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_focus: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_pick: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_start: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_returns: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_source: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caps_lock_switches: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub special_keys: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gamepads: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_touch: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub microphone: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<u32>,
}

pub const HOST_VERSION: &str = "0.7.0";

pub fn window_list_with_capabilities(
    host: &str,
    windows: &[WindowEntry],
    active: Source,
    launch_id: &str,
    lock: LockState,
    clipboard: Option<u32>,
    desktop: Option<&DesktopList>,
    caps: WindowCapabilities,
) -> Vec<u8> {
    let locked = lock != LockState::Unlocked;
    let mut v = json!({
        "macName": host,
        "windows": if locked { &[][..] } else { windows },
        "active": if locked { Source::None.to_json() } else { active.to_json() },
        "launchID": launch_id,
        "hostVersion": "0.7.0",
        "protocol": 1,
        "recordings":1,
    });
    if locked {
        v["locked"] = json!(true);

        let kept = WindowCapabilities {
            stats: caps.stats,
            connection_test: caps.connection_test,
            device_takes: caps.device_takes,
            text_focus: caps.text_focus,
            unlock_typing: caps.unlock_typing,
            native_touch: (lock == LockState::Locked)
                .then_some(caps.native_touch)
                .flatten(),
            ..Default::default()
        };
        if let Value::Object(fields) = serde_json::to_value(kept).expect("capabilities encode") {
            v.as_object_mut().unwrap().extend(fields);
        }
    }
    if lock == LockState::OffConsole {
        v["offConsole"] = json!(true);
    }
    if !locked {
        if let Value::Object(fields) = serde_json::to_value(caps).expect("capabilities encode") {
            v.as_object_mut().unwrap().extend(fields);
        }
        if let Some(generation) = clipboard {
            v["clipboard"] = json!(generation);
        }
        if let Some(desktop) = desktop.filter(|desktop| {
            desktop.displays >= 2
                && (1..=desktop.displays).contains(&desktop.display)
                && desktop.names.len() == desktop.displays as usize
        }) {
            v["desktopDisplays"] = json!(desktop.displays);
            v["desktopDisplay"] = json!(desktop.display);
            v["desktopDisplayNames"] = json!(desktop.names);
        }
    }
    serde_json::to_vec(&v).expect("a window list encodes")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Running {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub mbps: u32,
}

pub const VIRTUAL_DESKTOP_UNAVAILABLE: &str =
    "Virtual desktop requires a Windows virtual display driver";

pub fn host_settings(
    fps: u32,
    bitrate: u64,
    running: Option<Running>,
    answering: Option<i64>,
) -> Vec<u8> {
    let state=HostSettingsState{
        settings:StreamSettings{max_fps:fps.into(), bitrate, capture_scale:1., virtual_desktop: Some(false), virtual_desktop_apps: Some(false), ..Default::default()},
        virtual_desktop_state: Some(VirtualDesktopState { available:false, shown:false, note:Some(VIRTUAL_DESKTOP_UNAVAILABLE.into()), size:None, hz:None, matches_device:None }),
        virtual_display_note:Some("This host does not provide virtual displays.".into()),
        stream:running.map(|r| json!({"width":r.width,"height":r.height,"fps":r.fps,"mbps":r.mbps,"onVirtualDisplay":false})),
        answering, ..Default::default()
    };
    serde_json::to_vec(&state).expect("settings encode")
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Address {
    pub host: String,
    pub kind: String,
    pub via: String,
}

pub fn signed_host_info(
    id: &Identity,
    name: &str,
    issued_at: f64,
    remote_access: bool,
    port: u16,
    addresses: &[Address],
) -> Option<Vec<u8>> {
    let info = serde_json::to_vec(&json!({
        "v": 1,
        "macID": id.mac_id(),
        "name": name,
        "issuedAt": issued_at,
        "remoteAccess": remote_access,
        "remotePort": port,
        "internet": false,
        "addresses": addresses,
    }))
    .ok()?;
    let sig = id.sign(&info).ok()?;
    serde_json::to_vec(&json!({"info": b64(&info), "key": b64(&id.point), "sig": b64(&sig)})).ok()
}

#[derive(Clone, Debug, Deserialize)]
pub struct PairRequest {
    pub v: i64,
    pub method: String,
    pub proof: String,
    pub name: String,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct PairResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
    #[serde(rename = "macID", skip_serializing_if = "Option::is_none")]
    pub mac_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "recognitionKey", skip_serializing_if = "Option::is_none")]
    pub recognition_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(rename = "triesLeft", skip_serializing_if = "Option::is_none")]
    pub tries_left: Option<u32>,
    #[serde(rename = "retryAfter", skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<f64>,
}

impl PairResult {
    pub fn refused(reason: &str) -> PairResult {
        PairResult {
            reason: Some(reason.into()),
            ..Default::default()
        }
    }
}

pub fn occupied_notice() -> Vec<u8> {
    goodbye(
        "occupied",
        Some("Another device is using this PC. Disconnect it, then try again."),
        Some(false),
    )
}

pub fn goodbye(reason: &str, message: Option<&str>, reconnect: Option<bool>) -> Vec<u8> {
    let mut v = json!({"reason": reason});
    if let Some(m) = message {
        v["message"] = json!(m);
    }
    if let Some(r) = reconnect {
        v["reconnect"] = json!(r);
    }
    serde_json::to_vec(&v).expect("a goodbye encodes")
}

pub fn decodes_as_goodbye(text: &str) -> bool {
    serde_json::from_str::<GoodbyeFields>(text).is_ok()
}

struct GoodbyeFields;

impl<'de> Deserialize<'de> for GoodbyeFields {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> serde::de::Visitor<'de> for Fields {
            type Value = GoodbyeFields;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a goodbye")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<GoodbyeFields, A::Error> {
                let mut seen = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    if seen.contains(&key) {
                        map.next_value::<serde::de::IgnoredAny>()?;
                        continue;
                    }
                    match key.as_str() {
                        "reason" => drop(map.next_value::<String>()?),
                        "message" | "minimumVersion" => drop(map.next_value::<Option<String>>()?),
                        "reconnect" => drop(map.next_value::<Option<bool>>()?),
                        _ => drop(map.next_value::<serde::de::IgnoredAny>()?),
                    }
                    seen.push(key);
                }
                if !seen.iter().any(|key| key == "reason") {
                    return Err(serde::de::Error::missing_field("reason"));
                }
                Ok(GoodbyeFields)
            }
        }
        d.deserialize_map(Fields)
    }
}

pub fn safe_label(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut joins = EmojiJoins::default();
    let mut out = String::new();
    let mut count = 0;
    let mut space = false;

    let mut half_flag = false;

    let mut after_zwj = false;
    for (i, &c) in chars.iter().enumerate() {
        let kept_join = joins.keeps(&chars, i);
        if kept_join && !space && !out.is_empty() {
            out.push(c);
            half_flag = false;
            after_zwj = c == '\u{200D}';
            continue;
        }
        if c.is_whitespace() {
            space = !out.is_empty();
            after_zwj = false;
            continue;
        }
        if c.is_control() || !printable(c) {
            continue;
        }
        if space {
            space = false;
            half_flag = false;
            after_zwj = false;
            count += 1;

            if count > limit || (count == limit && !extends(c)) {
                break;
            }
            out.push(' ');
        }
        let indicator = matches!(c, '\u{1F1E6}'..='\u{1F1FF}');
        let joined_emoji = after_zwj && EmojiJoins::is_part(c);
        after_zwj = false;
        if out.is_empty() || !(extends(c) || joined_emoji || (indicator && half_flag)) {
            count += 1;
            if count > limit {
                break;
            }
        }
        half_flag = indicator && !half_flag;
        out.push(c);
    }
    out
}

#[derive(Default)]
struct EmojiJoins {
    in_row: usize,
    tags_until: usize,
}

impl EmojiJoins {
    const MOST: usize = 3;
    const FLAG: char = '\u{1F3F4}';
    const JOINER: char = '\u{200D}';
    const GB_FLAGS: [[u32; 6]; 3] = [
        [0xE0067, 0xE0062, 0xE0065, 0xE006E, 0xE0067, 0xE007F],
        [0xE0067, 0xE0062, 0xE0073, 0xE0063, 0xE0074, 0xE007F],
        [0xE0067, 0xE0062, 0xE0077, 0xE006C, 0xE0073, 0xE007F],
    ];

    fn keeps(&mut self, all: &[char], i: usize) -> bool {
        if i < self.tags_until {
            return true;
        }
        let c = all[i];
        if c == Self::FLAG {
            let tail = &all[i + 1..];
            if tail.len() >= 6
                && Self::GB_FLAGS.iter().any(|tags| {
                    tail[..6]
                        .iter()
                        .zip(tags.iter())
                        .all(|(&ch, &tag)| ch as u32 == tag)
                })
            {
                self.tags_until = i + 7;
                return false;
            }
        }
        if c != Self::JOINER {
            if !Self::is_part(c) && !Self::modifies(c) {
                self.in_row = 0;
            } else if Self::is_part(c) && i > 0 && all[i - 1] != Self::JOINER {
                self.in_row = 0;
            }
            return false;
        }
        let mut before = i;
        while before > 0 && Self::modifies(all[before - 1]) {
            before -= 1;
        }
        if before == 0
            || !Self::is_part(all[before - 1])
            || i + 1 >= all.len()
            || !Self::is_part(all[i + 1])
            || self.in_row >= Self::MOST
        {
            return false;
        }
        self.in_row += 1;
        true
    }

    fn is_part(c: char) -> bool {
        let v = c as u32;
        if v < 0x203C || matches!(v, 0x1F3FB..=0x1F3FF) {
            return false;
        }
        matches!(
            v,
            0x203C | 0x2049 | 0x2122 | 0x2139 | 0x2194..=0x2199 | 0x21A9..=0x21AA
                | 0x231A..=0x231B | 0x2328 | 0x23CF | 0x23E9..=0x23F3 | 0x23F8..=0x23FA
                | 0x24C2 | 0x25AA..=0x25AB | 0x25B6 | 0x25C0 | 0x25FB..=0x25FE
                | 0x2600..=0x27BF | 0x2934..=0x2935 | 0x2B05..=0x2B07 | 0x2B1B..=0x2B1C
                | 0x2B50 | 0x2B55 | 0x3030 | 0x303D | 0x3297 | 0x3299
                | 0x1F000..=0x1FAFF
        )
    }

    fn modifies(c: char) -> bool {
        matches!(c, '\u{1F3FB}'..='\u{1F3FF}' | '\u{FE0F}')
    }
}

pub struct StreamRate;

impl StreamRate {
    pub const LEAST: u32 = 24;
    pub const UNSAID: u32 = 60;

    pub fn stream(asked: &[u32], limit: u32) -> u32 {
        limit.min(
            asked
                .iter()
                .copied()
                .max()
                .unwrap_or(Self::UNSAID)
                .max(Self::LEAST),
        )
    }

    pub fn bitrate(per60: u64, fps: u32) -> u64 {
        per60.saturating_mul(u64::from(fps)) / 60
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraFormat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter_sets: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraFrame {
    pub epoch: u16,
    pub seq: u32,
    pub data: Vec<u8>,
}

impl CameraFrame {
    pub const HEADER_BYTES: usize = 7;
    pub const MAX_DATA_BYTES: usize = 262_144;
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraDemand {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyframe: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bitrate: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraMessage {
    Format(CameraFormat),
    Frame(CameraFrame),
    Demand(CameraDemand),
}

impl CameraMessage {
    pub const GENERATION: u32 = 1;
    pub const TYPE_FORMAT: u8 = 1;
    pub const TYPE_FRAME: u8 = 2;
    pub const TYPE_DEMAND: u8 = 3;
    pub const MAX_FORMAT_PAYLOAD: usize = 4096;
    pub const MAX_FRAME_PAYLOAD: usize = CameraFrame::HEADER_BYTES + CameraFrame::MAX_DATA_BYTES;
    pub const MAX_DEMAND_PAYLOAD: usize = 4096;

    pub fn parse(payload: &[u8]) -> Option<Self> {
        let (&kind_byte, body) = payload.split_first()?;
        match kind_byte {
            Self::TYPE_FORMAT => {
                if payload.len() > Self::MAX_FORMAT_PAYLOAD {
                    return None;
                }
                serde_json::from_slice(body).ok().map(Self::Format)
            }
            Self::TYPE_FRAME => {
                if payload.len() <= CameraFrame::HEADER_BYTES
                    || payload.len() > Self::MAX_FRAME_PAYLOAD
                {
                    return None;
                }
                let epoch = u16::from_be_bytes([body[0], body[1]]);
                let seq = u32::from_be_bytes([body[2], body[3], body[4], body[5]]);
                Some(Self::Frame(CameraFrame {
                    epoch,
                    seq,
                    data: body[6..].to_vec(),
                }))
            }
            Self::TYPE_DEMAND => {
                if payload.len() > Self::MAX_DEMAND_PAYLOAD {
                    return None;
                }
                serde_json::from_slice(body).ok().map(Self::Demand)
            }
            _ => None,
        }
    }

    pub fn encode(&self) -> Option<Vec<u8>> {
        match self {
            Self::Format(fmt) => {
                let mut out = vec![Self::TYPE_FORMAT];
                out.extend_from_slice(&serde_json::to_vec(fmt).ok()?);
                (out.len() <= Self::MAX_FORMAT_PAYLOAD).then_some(out)
            }
            Self::Frame(frame) => {
                if frame.data.is_empty() || frame.data.len() > CameraFrame::MAX_DATA_BYTES {
                    return None;
                }
                let mut out = Vec::with_capacity(CameraFrame::HEADER_BYTES + frame.data.len());
                out.push(Self::TYPE_FRAME);
                out.extend_from_slice(&frame.epoch.to_be_bytes());
                out.extend_from_slice(&frame.seq.to_be_bytes());
                out.extend_from_slice(&frame.data);
                Some(out)
            }
            Self::Demand(demand) => {
                let mut out = vec![Self::TYPE_DEMAND];
                out.extend_from_slice(&serde_json::to_vec(demand).ok()?);
                (out.len() <= Self::MAX_DEMAND_PAYLOAD).then_some(out)
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MicrophoneFormat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames_per_packet: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priming_frames: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookie: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MicrophoneMessage {
    Format(MicrophoneFormat),
    Packets(Vec<u8>),
    Stop,
}

impl MicrophoneMessage {
    pub const GENERATION: u32 = 1;
    pub const TYPE_FORMAT: u8 = 1;
    pub const TYPE_PACKETS: u8 = 2;
    pub const TYPE_STOP: u8 = 3;
    pub const MAX_FORMAT_PAYLOAD: usize = 4096;
    pub const MAX_PACKETS_PAYLOAD: usize = 65_536;

    pub fn parse(payload: &[u8]) -> Option<Self> {
        let (&kind_byte, body) = payload.split_first()?;
        match kind_byte {
            Self::TYPE_FORMAT => {
                if payload.len() > Self::MAX_FORMAT_PAYLOAD {
                    return None;
                }
                serde_json::from_slice(body).ok().map(Self::Format)
            }
            Self::TYPE_PACKETS => {
                if body.len() < 8 || payload.len() > Self::MAX_PACKETS_PAYLOAD {
                    return None;
                }
                Some(Self::Packets(body.to_vec()))
            }
            Self::TYPE_STOP if body.is_empty() => Some(Self::Stop),
            _ => None,
        }
    }

    pub fn encode(&self) -> Option<Vec<u8>> {
        match self {
            Self::Format(fmt) => {
                let mut out = vec![Self::TYPE_FORMAT];
                out.extend_from_slice(&serde_json::to_vec(fmt).ok()?);
                (out.len() <= Self::MAX_FORMAT_PAYLOAD).then_some(out)
            }
            Self::Packets(body) => {
                if body.len() < 8 || body.len() + 1 > Self::MAX_PACKETS_PAYLOAD {
                    return None;
                }
                let mut out = Vec::with_capacity(1 + body.len());
                out.push(Self::TYPE_PACKETS);
                out.extend_from_slice(body);
                Some(out)
            }
            Self::Stop => Some(vec![Self::TYPE_STOP]),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlockRequest {
    pub password: String,
    pub token: i64,
}

impl UnlockRequest {
    pub const MAX_LENGTH: usize = 256;
    pub const MAX_PAYLOAD: usize = 8192;
    pub const REFUSAL_LINE_SPACING_SECS: u64 = 10;

    pub fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() > Self::MAX_PAYLOAD {
            return None;
        }
        serde_json::from_slice(payload).ok()
    }

    pub fn is_valid_password(password: &str) -> bool {
        !password.is_empty()
            && password.chars().count() <= Self::MAX_LENGTH
            && !password.chars().any(char::is_control)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlockAnswer {
    pub token: i64,
    pub result: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<String>,
}

impl UnlockAnswer {
    pub fn refused(token: i64, result: &str) -> Self {
        Self {
            token,
            result: result.to_string(),
            follow: None,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("unlock answer encodes")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BringToDesktop {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    #[serde(rename = "bundleID", default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<bool>,
}

impl BringToDesktop {
    pub const GENERATION: u32 = 1;
    pub const MAX_PAYLOAD: usize = 4096;

    pub fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() > Self::MAX_PAYLOAD {
            return None;
        }
        serde_json::from_slice(payload).ok()
    }

    pub fn encode(&self) -> Option<Vec<u8>> {
        let out = serde_json::to_vec(self).ok()?;
        (out.len() <= Self::MAX_PAYLOAD).then_some(out)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PadState {
    pub slot: u8,
    pub held: u32,
    pub tapped: u32,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
    pub lt: u16,
    pub rt: u16,
}

impl PadState {
    pub const KNOWN_BUTTONS: u32 = (1 << 22) - 1;
    pub const WIRE_BYTES: usize = 21;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PadStates {
    pub seq: u16,
    pub pads: Vec<PadState>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PadDescriptor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PadList {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pads: Option<Vec<PadDescriptor>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PadPlayer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PadStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub players: Option<Vec<PadPlayer>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GamepadMessage {
    States(PadStates),
    List(PadList),
    Status(PadStatus),
    Skipped,
}

impl GamepadMessage {
    pub const GENERATION: u32 = 1;
    pub const MAX_PADS: usize = 4;
    pub const STATES_HEAD_BYTES: usize = 4;
    pub const MAX_STATES_BYTES: usize =
        Self::STATES_HEAD_BYTES + Self::MAX_PADS * PadState::WIRE_BYTES;
    pub const MAX_JSON_BYTES: usize = 4096;
    pub const TYPE_STATES: u8 = 1;
    pub const TYPE_LIST: u8 = 2;
    pub const TYPE_RUMBLE: u8 = 3;
    pub const TYPE_STATUS: u8 = 4;

    pub fn parse(payload: &[u8]) -> Self {
        let Some((&kind_byte, body)) = payload.split_first() else {
            return Self::Skipped;
        };
        match kind_byte {
            Self::TYPE_STATES => {
                if payload.len() > Self::MAX_STATES_BYTES || body.len() < 3 {
                    return Self::Skipped;
                }
                let seq = u16::from_be_bytes([body[0], body[1]]);
                let count = usize::from(body[2]);
                if !(1..=Self::MAX_PADS).contains(&count)
                    || payload.len() != Self::STATES_HEAD_BYTES + count * PadState::WIRE_BYTES
                {
                    return Self::Skipped;
                }
                let mut seen = [false; Self::MAX_PADS];
                let mut pads = Vec::with_capacity(count);
                for idx in 0..count {
                    let b =
                        &body[3 + idx * PadState::WIRE_BYTES..3 + (idx + 1) * PadState::WIRE_BYTES];
                    let slot = b[0];
                    if usize::from(slot) >= Self::MAX_PADS || seen[usize::from(slot)] {
                        return Self::Skipped;
                    }
                    seen[usize::from(slot)] = true;
                    let u32_at =
                        |o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
                    let axis = |o: usize| i16::from_be_bytes([b[o], b[o + 1]]).max(-32767);
                    let u16_at = |o: usize| u16::from_be_bytes([b[o], b[o + 1]]);
                    pads.push(PadState {
                        slot,
                        held: u32_at(1) & PadState::KNOWN_BUTTONS,
                        tapped: u32_at(5) & PadState::KNOWN_BUTTONS,
                        lx: axis(9),
                        ly: axis(11),
                        rx: axis(13),
                        ry: axis(15),
                        lt: u16_at(17),
                        rt: u16_at(19),
                    });
                }
                Self::States(PadStates { seq, pads })
            }
            Self::TYPE_LIST => {
                if payload.len() > Self::MAX_JSON_BYTES {
                    return Self::Skipped;
                }
                let Ok(list) = serde_json::from_slice::<PadList>(body) else {
                    return Self::Skipped;
                };
                if let Some(pads) = &list.pads {
                    let mut seen = [false; Self::MAX_PADS];
                    for p in pads {
                        let Some(slot) = p.slot.and_then(|s| usize::try_from(s).ok()) else {
                            return Self::Skipped;
                        };
                        if slot >= Self::MAX_PADS || seen[slot] {
                            return Self::Skipped;
                        }
                        seen[slot] = true;
                    }
                }
                Self::List(list)
            }
            Self::TYPE_STATUS => {
                if payload.len() > Self::MAX_JSON_BYTES {
                    return Self::Skipped;
                }
                serde_json::from_slice(body)
                    .map(Self::Status)
                    .unwrap_or(Self::Skipped)
            }
            Self::TYPE_RUMBLE | _ => Self::Skipped,
        }
    }

    pub fn encode(&self) -> Option<Vec<u8>> {
        match self {
            Self::States(s) => {
                if !(1..=Self::MAX_PADS).contains(&s.pads.len()) {
                    return None;
                }
                let mut seen = [false; Self::MAX_PADS];
                let mut out = Vec::with_capacity(
                    Self::STATES_HEAD_BYTES + s.pads.len() * PadState::WIRE_BYTES,
                );
                out.push(Self::TYPE_STATES);
                out.extend_from_slice(&s.seq.to_be_bytes());
                out.push(s.pads.len() as u8);
                for p in &s.pads {
                    if usize::from(p.slot) >= Self::MAX_PADS || seen[usize::from(p.slot)] {
                        return None;
                    }
                    seen[usize::from(p.slot)] = true;
                    out.push(p.slot);
                    out.extend_from_slice(&(p.held & PadState::KNOWN_BUTTONS).to_be_bytes());
                    out.extend_from_slice(&(p.tapped & PadState::KNOWN_BUTTONS).to_be_bytes());
                    out.extend_from_slice(&p.lx.max(-32767).to_be_bytes());
                    out.extend_from_slice(&p.ly.max(-32767).to_be_bytes());
                    out.extend_from_slice(&p.rx.max(-32767).to_be_bytes());
                    out.extend_from_slice(&p.ry.max(-32767).to_be_bytes());
                    out.extend_from_slice(&p.lt.to_be_bytes());
                    out.extend_from_slice(&p.rt.to_be_bytes());
                }
                Some(out)
            }
            Self::List(list) => {
                let mut out = vec![Self::TYPE_LIST];
                out.extend_from_slice(&serde_json::to_vec(list).ok()?);
                (out.len() <= Self::MAX_JSON_BYTES).then_some(out)
            }
            Self::Status(status) => {
                let mut out = vec![Self::TYPE_STATUS];
                out.extend_from_slice(&serde_json::to_vec(status).ok()?);
                (out.len() <= Self::MAX_JSON_BYTES).then_some(out)
            }
            Self::Skipped => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DictatedBreak {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backspaces: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<i64>,
}

impl DictatedBreak {
    pub const GENERATION: u32 = 1;
    pub const MAX_EDIT: usize = 4_000;
    pub const MAX_PAYLOAD: usize = 65_536;

    pub fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() > Self::MAX_PAYLOAD {
            return None;
        }
        serde_json::from_slice(payload).ok()
    }

    pub fn encode(&self) -> Option<Vec<u8>> {
        let out = serde_json::to_vec(self).ok()?;
        (out.len() <= Self::MAX_PAYLOAD).then_some(out)
    }

    pub fn is_edit(&self) -> bool {
        if self.field.is_none()
            || self.ask.is_some()
            || self.answer.is_some()
            || self.dropped.is_some()
        {
            return false;
        }
        let Ok(backspaces) = usize::try_from(self.backspaces.unwrap_or(0)) else {
            return false;
        };
        let len = self.text.as_deref().map_or(0, |s| s.chars().count());
        backspaces <= Self::MAX_EDIT && len <= Self::MAX_EDIT && (backspaces > 0 || len > 0)
    }
}

pub struct NativeTouch;

impl NativeTouch {
    pub const FINGERS: usize = 10;

    pub const REPEATS_SECS: f64 = 0.1;
    pub const SILENCE_SECS: f64 = 0.7;

    pub const NOT: u32 = 0;
    pub const CAN: u32 = 1;
    pub const READY: u32 = 2;
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct TouchFinger {
    pub id: i64,
    pub x: f64,
    pub y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
}

impl TouchFinger {
    pub const UP: &'static str = "up";

    pub const CANCEL: &'static str = "cancel";

    pub fn new(id: i64, x: f64, y: f64, end: Option<String>) -> Self {
        Self {
            id,
            x: Self::rounded(x),
            y: Self::rounded(y),
            end,
        }
    }

    pub fn rounded(v: f64) -> f64 {
        (v * 100_000.0).round() / 100_000.0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct TouchFrame {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touches: Option<Vec<TouchFinger>>,
}

impl TouchFrame {
    pub const MAX_PAYLOAD: usize = 4096;

    pub fn checked(self) -> Option<Self> {
        if self.on.is_none() && self.touches.is_none() {
            return None;
        }
        if let Some(touches) = &self.touches {
            if touches.len() > NativeTouch::FINGERS {
                return None;
            }
            let mut seen = [false; NativeTouch::FINGERS + 1];
            for f in touches {
                if !(1..=(NativeTouch::FINGERS as i64)).contains(&f.id)
                    || !f.x.is_finite()
                    || !f.y.is_finite()
                {
                    return None;
                }
                let slot = f.id as usize;
                if seen[slot] {
                    return None;
                }
                seen[slot] = true;
                if !matches!(
                    f.end.as_deref(),
                    None | Some(TouchFinger::UP) | Some(TouchFinger::CANCEL)
                ) {
                    return None;
                }
            }
        }
        Some(self)
    }

    pub fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() > Self::MAX_PAYLOAD {
            return None;
        }
        serde_json::from_slice::<Self>(payload).ok()?.checked()
    }

    pub fn encode(&self) -> Option<Vec<u8>> {
        self.clone().checked()?;
        let out = serde_json::to_vec(self).ok()?;
        (out.len() <= Self::MAX_PAYLOAD).then_some(out)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsAsk {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<bool>,
}

impl StatsAsk {
    pub const MAX_PAYLOAD: usize = 4096;

    pub fn wants(payload: &[u8]) -> Option<bool> {
        if payload.len() > Self::MAX_PAYLOAD {
            return None;
        }
        let ask: Self = serde_json::from_slice(payload).ok()?;
        Some(ask.stop != Some(true))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MacStats {
    #[serde(rename = "macOS", default, skip_serializing_if = "Option::is_none")]
    pub mac_os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoded: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encode_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encode_max_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_hz: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_max_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_mbps: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_mbps: Option<i64>,
}

impl MacStats {
    pub const GENERATION: u32 = 1;
    pub const MAX_PAYLOAD: usize = 4096;
    pub const HARDWARE: &'static str = "hardware";
    pub const SOFTWARE: &'static str = "software";

    pub fn tenth(ms: f64) -> Option<f64> {
        ms.is_finite().then(|| (ms.max(0.0) * 10.0).round() / 10.0)
    }

    pub fn encode(&self) -> Option<Vec<u8>> {
        let out = serde_json::to_vec(self).ok()?;
        (out.len() <= Self::MAX_PAYLOAD).then_some(out)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConnectionTestStep {
    Start,
    Down,
    Up,
    UpEnd,
    Picture,
    Result,
    End,
}

impl ConnectionTestStep {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Down => "down",
            Self::Up => "up",
            Self::UpEnd => "upEnd",
            Self::Picture => "picture",
            Self::Result => "result",
            Self::End => "end",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "start" => Some(Self::Start),
            "down" => Some(Self::Down),
            "up" => Some(Self::Up),
            "upEnd" => Some(Self::UpEnd),
            "picture" => Some(Self::Picture),
            "result" => Some(Self::Result),
            "end" => Some(Self::End),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTestSide {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wifi: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cellular: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router_silent: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_power: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpn: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_data: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_wireless: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wifi_on: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firewall: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTestAsk {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTestAnswer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<ConnectionTestSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_skip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture_skip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Value>,
}

impl ConnectionTestAnswer {
    pub fn to_step(test: Option<i64>, step: ConnectionTestStep) -> Self {
        Self {
            test,
            to: Some(step.as_str().to_string()),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConnectionTestMessage {
    Ask(ConnectionTestAsk),
    Answer(ConnectionTestAnswer),
    Padding(usize),
}

impl ConnectionTestMessage {
    pub const GENERATION: u32 = 1;
    pub const MAX_JSON: usize = 16 * 1024;
    pub const PIECE: usize = 64 * 1024;
    pub const BURST_SECS: f64 = 2.0;
    pub const MOST_SECS: f64 = 45.0;
    pub const QUIET_SECS: f64 = 12.0;
    pub const TYPE_ASK: u8 = 1;
    pub const TYPE_ANSWER: u8 = 2;
    pub const TYPE_PADDING: u8 = 3;

    pub fn burst_bytes(away: bool, up: bool) -> usize {
        if away {
            if up {
                5_000_000
            } else {
                8_000_000
            }
        } else {
            100_000_000
        }
    }

    pub fn parse(payload: &[u8]) -> Option<Self> {
        let (&kind_byte, body) = payload.split_first()?;
        if kind_byte == Self::TYPE_PADDING {
            return Some(Self::Padding(payload.len()));
        }
        if payload.len() > Self::MAX_JSON + 1 {
            return None;
        }
        match kind_byte {
            Self::TYPE_ASK => serde_json::from_slice(body).ok().map(Self::Ask),
            Self::TYPE_ANSWER => serde_json::from_slice(body).ok().map(Self::Answer),
            _ => None,
        }
    }

    pub fn encode_ask(ask: &ConnectionTestAsk) -> Option<Vec<u8>> {
        let mut out = vec![Self::TYPE_ASK];
        out.extend_from_slice(&serde_json::to_vec(ask).ok()?);
        (out.len() <= Self::MAX_JSON + 1).then_some(out)
    }

    pub fn encode_answer(answer: &ConnectionTestAnswer) -> Option<Vec<u8>> {
        let mut out = vec![Self::TYPE_ANSWER];
        out.extend_from_slice(&serde_json::to_vec(answer).ok()?);
        (out.len() <= Self::MAX_JSON + 1).then_some(out)
    }

    pub fn padding_payload(seed: u64) -> Vec<u8> {
        let len = Self::PIECE - crate::wire::HEADER_LEN;
        let mut body = vec![0u8; len];
        body[0] = Self::TYPE_PADDING;

        let mut state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut i = 1;
        while i < len {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            let bytes = z.to_le_bytes();
            let take = (len - i).min(8);
            body[i..i + take].copy_from_slice(&bytes[..take]);
            i += take;
        }
        body
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConnectionTestBurst {
    began: Option<f64>,
    marks: Vec<(f64, usize)>,
    pub bytes: usize,
}

impl ConnectionTestBurst {
    const LEAST_SECS: f64 = 0.01;

    pub fn came(&mut self, count: usize, at: f64) {
        if self.began.is_none() {
            self.began = Some(at);
        }
        self.bytes = self.bytes.saturating_add(count);
        self.marks.push((at, self.bytes));
    }

    pub fn mbps(&self) -> Option<f64> {
        let began = self.began?;
        let &(last_at, last_bytes) = self.marks.last()?;
        if last_at - began < Self::LEAST_SECS {
            return None;
        }
        let from = began + 0.5_f64.min((last_at - began) / 4.0);
        let &(start_at, start_bytes) = self.marks.iter().rev().find(|&&(t, _)| t <= from)?;
        if last_at <= start_at || last_bytes <= start_bytes {
            return None;
        }
        let mbps = (last_bytes - start_bytes) as f64 * 8.0 / (last_at - start_at) / 1_000_000.0;
        MacStats::tenth(mbps)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ConnectionTestTurn {
    pub active: bool,
    pub test: i64,
    pub away: bool,
    began: f64,
    heard: f64,
    done: Vec<ConnectionTestStep>,
    speed_skip: Option<String>,
    takes_padding: bool,
    pub burst: ConnectionTestBurst,
}

impl ConnectionTestTurn {
    pub fn start(&mut self, test: i64, away: bool, speed_skip: Option<String>, now: f64) {
        *self = Self {
            active: true,
            test,
            away,
            began: now,
            heard: now,
            done: vec![ConnectionTestStep::Start],
            speed_skip,
            takes_padding: false,
            burst: ConnectionTestBurst::default(),
        };
    }

    pub fn takes(&mut self, step: ConnectionTestStep, test: i64, now: f64) -> bool {
        if !self.active || self.test != test || self.expired(now) {
            return false;
        }
        if !self.done.iter().all(|&prev| prev < step) {
            return false;
        }
        match step {
            ConnectionTestStep::Down | ConnectionTestStep::Up => {
                if self.speed_skip.is_some() {
                    return false;
                }
            }
            ConnectionTestStep::UpEnd => {
                if !self.done.contains(&ConnectionTestStep::Up) {
                    return false;
                }
            }
            ConnectionTestStep::Start => return false,
            ConnectionTestStep::Picture | ConnectionTestStep::Result | ConnectionTestStep::End => {}
        }
        self.heard = now;
        self.done.push(step);
        self.takes_padding = step == ConnectionTestStep::Up;
        if step == ConnectionTestStep::Up {
            self.burst = ConnectionTestBurst::default();
        }
        true
    }

    pub fn padding(&mut self, wire_bytes: usize, now: f64) -> bool {
        if !self.active {
            return true;
        }
        let limit =
            ConnectionTestMessage::burst_bytes(self.away, true) + 2 * ConnectionTestMessage::PIECE;
        if !self.takes_padding || self.burst.bytes.saturating_add(wire_bytes) > limit {
            return false;
        }
        self.heard = now;
        self.burst.came(wire_bytes, now);
        true
    }

    pub fn works(&mut self, now: f64) {
        if self.active {
            self.heard = now;
        }
    }

    pub fn expired(&self, now: f64) -> bool {
        self.active
            && (now - self.began > ConnectionTestMessage::MOST_SECS
                || now - self.heard > ConnectionTestMessage::QUIET_SECS)
    }

    pub fn end(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppDatesAsk {
    pub of: String,
}

impl AppDatesAsk {
    pub const MAX_PAYLOAD: usize = 4096;
    pub const USED: &'static str = "used";
    pub const UPDATED: &'static str = "updated";

    pub fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() > Self::MAX_PAYLOAD {
            return None;
        }
        let ask: Self = serde_json::from_slice(payload).ok()?;
        (ask.of == Self::USED || ask.of == Self::UPDATED).then_some(ask)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppDates {
    pub of: String,
    pub dates: std::collections::BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<Vec<String>>,
}

impl AppDates {
    pub const GENERATION: u32 = 1;

    pub fn parse(payload: &[u8]) -> Option<Self> {
        let mut answer: Self = serde_json::from_slice(payload).ok()?;
        if answer.of != AppDatesAsk::USED && answer.of != AppDatesAsk::UPDATED {
            return None;
        }
        answer
            .dates
            .retain(|_, &mut v| v.is_finite() && v > 0.0 && v < 1e11);
        Some(answer)
    }

    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("app dates encode")
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppUseRecord {
    dates: std::collections::BTreeMap<String, f64>,
}

impl AppUseRecord {
    pub const LIMIT: usize = 400;

    pub fn note(&mut self, bundle_id: &str, now: f64) {
        if bundle_id.is_empty() || !now.is_finite() || now <= 0.0 || now >= 1e11 {
            return;
        }
        self.dates.insert(bundle_id.to_string(), now.floor());
        if self.dates.len() > Self::LIMIT {
            if let Some(oldest) = self
                .dates
                .iter()
                .min_by(|a, b| a.1.total_cmp(b.1).then_with(|| a.0.cmp(b.0)))
                .map(|(k, _)| k.clone())
            {
                self.dates.remove(&oldest);
            }
        }
    }

    pub fn dates(&self) -> &std::collections::BTreeMap<String, f64> {
        &self.dates
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextFocus {
    pub editable: bool,
    #[serde(default)]
    pub secure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tap: Option<bool>,
}

impl TextFocus {
    pub const GENERATION: u32 = 1;

    pub fn new(editable: bool, secure: bool, tap: bool) -> Self {
        Self {
            editable,
            secure: editable && secure,
            tap: (editable && tap).then_some(true),
        }
    }

    pub fn parse(payload: &[u8]) -> Option<Self> {
        let raw: Self = serde_json::from_slice(payload).ok()?;
        Some(Self::new(raw.editable, raw.secure, raw.tap == Some(true)))
    }

    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("text focus encodes")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextFocusAsk {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<bool>,
}

impl TextFocusAsk {
    pub const MAX_PAYLOAD: usize = 4096;

    pub fn wants(payload: &[u8]) -> Option<bool> {
        if payload.len() > Self::MAX_PAYLOAD {
            return None;
        }
        let ask: Self = serde_json::from_slice(payload).ok()?;
        Some(ask.stop != Some(true))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceTakes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<bool>,
}

impl DeviceTakes {
    pub const GENERATION: u32 = 1;
    pub const MAX_PAYLOAD: usize = 4096;

    pub fn new(picture: bool, sound: bool) -> Self {
        Self {
            picture: (!picture).then_some(false),
            sound: (!sound).then_some(false),
        }
    }

    pub fn takes_picture(self) -> bool {
        self.picture != Some(false)
    }

    pub fn takes_sound(self) -> bool {
        self.sound != Some(false)
    }

    pub fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() > Self::MAX_PAYLOAD {
            return None;
        }
        let raw: Self = serde_json::from_slice(payload).ok()?;
        Some(Self::new(raw.takes_picture(), raw.takes_sound()))
    }

    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("device takes encodes")
    }
}

fn unicode_escape(mut escaped: impl Iterator<Item = char>) -> bool {
    escaped.next() == Some('\\') && escaped.next() == Some('u')
}

fn invisible_mark(c: char) -> bool {
    matches!(c, '\u{034F}' | '\u{17B4}'..='\u{17B5}' | '\u{180B}'..='\u{180D}' | '\u{180F}'
        | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

fn filler(c: char) -> bool {
    matches!(c, '\u{115F}'..='\u{1160}' | '\u{3164}' | '\u{FFA0}')
}

fn printable(c: char) -> bool {
    !unicode_escape(c.escape_debug())
        || invisible_mark(c)
        || filler(c)
        || !unicode_escape(String::from_iter(['x', c]).escape_debug().skip(1))
}

fn extends(c: char) -> bool {
    matches!(c, '\u{1F3FB}'..='\u{1F3FF}') || (!filler(c) && unicode_escape(c.escape_debug()))
}
