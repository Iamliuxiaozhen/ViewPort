use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Default keywords used to auto-detect common USB HDMI capture cards.
pub const DEFAULT_CAPTURE_KEYWORDS: &[&str] = &[
    "macrosilicon",
    "usb video",
    "hdmi",
    "capture",
    "ms2109",
    "ms2130",
];

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId(pub String);

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceKind {
    Video,
    Audio,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PixelFormat {
    Mjpeg,
    Yuy2,
    Nv12,
    Rgb,
    Other(String),
}

impl PixelFormat {
    pub fn as_label(&self) -> &str {
        match self {
            Self::Mjpeg => "MJPEG",
            Self::Yuy2 => "YUY2",
            Self::Nv12 => "NV12",
            Self::Rgb => "RGB",
            Self::Other(s) => s.as_str(),
        }
    }

    pub fn priority(&self) -> u8 {
        match self {
            Self::Mjpeg => 4,
            Self::Yuy2 => 3,
            Self::Nv12 => 2,
            Self::Rgb => 1,
            Self::Other(_) => 0,
        }
    }
}

impl fmt::Display for PixelFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_label())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FormatCap {
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
}

impl FormatCap {
    pub fn new(format: PixelFormat, width: u32, height: u32, fps: u32) -> Self {
        Self {
            format,
            width,
            height,
            fps_num: fps,
            fps_den: 1,
        }
    }

    pub fn fps(&self) -> f64 {
        if self.fps_den == 0 {
            0.0
        } else {
            f64::from(self.fps_num) / f64::from(self.fps_den)
        }
    }

    pub fn fps_rounded(&self) -> u32 {
        self.fps().round() as u32
    }

    pub fn short_resolution(&self) -> String {
        match (self.width, self.height) {
            (3840, 2160) => "4K".to_string(),
            (2560, 1440) => "1440p".to_string(),
            (1920, 1080) => "1080p".to_string(),
            (1280, 720) => "720p".to_string(),
            (w, h) => format!("{w}x{h}"),
        }
    }

    pub fn resolution_label(&self) -> String {
        format!("{}×{} · {}", self.width, self.height, self.fps_rounded())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub kind: DeviceKind,
    pub name: String,
    /// Platform path (e.g. `/dev/video2` or PulseAudio source name).
    pub path: String,
    pub caps: Vec<FormatCap>,
    pub properties: BTreeMap<String, String>,
}

impl DeviceInfo {
    pub fn display_label(&self) -> String {
        if self.path.is_empty() || self.name.contains(&self.path) {
            self.name.clone()
        } else {
            format!("{} · {}", self.name, self.path)
        }
    }
}

/// Select the best matching device from `devices`:
/// 1. Exact saved `DeviceId`
/// 2. Exact saved device name
/// 3. Capture-card keyword match on name or path (case-insensitive)
/// 4. First device in the list
pub fn select_preferred_device<'a>(
    devices: &'a [DeviceInfo],
    saved_id: Option<&str>,
    saved_name: Option<&str>,
    keywords: &[&str],
) -> Option<&'a DeviceInfo> {
    if devices.is_empty() {
        return None;
    }

    if let Some(id) = saved_id {
        if let Some(found) = devices.iter().find(|d| d.id.0 == id || d.path == id) {
            return Some(found);
        }
    }

    if let Some(name) = saved_name {
        if let Some(found) = devices.iter().find(|d| d.name == name) {
            return Some(found);
        }
    }

    for kw in keywords {
        let kw_lower = kw.to_ascii_lowercase();
        if let Some(found) = devices.iter().find(|d| {
            d.name.to_ascii_lowercase().contains(&kw_lower)
                || d.path.to_ascii_lowercase().contains(&kw_lower)
        }) {
            return Some(found);
        }
    }

    devices.first()
}

/// Default format fallback chain:
/// MJPEG 1080p60 -> MJPEG 1080p30 -> YUY2 720p60 -> MJPEG 720p60 -> YUY2 1080p30
pub fn default_format_fallbacks() -> Vec<FormatCap> {
    vec![
        FormatCap::new(PixelFormat::Mjpeg, 1920, 1080, 60),
        FormatCap::new(PixelFormat::Mjpeg, 1920, 1080, 30),
        FormatCap::new(PixelFormat::Yuy2, 1280, 720, 60),
        FormatCap::new(PixelFormat::Mjpeg, 1280, 720, 60),
        FormatCap::new(PixelFormat::Yuy2, 1920, 1080, 30),
    ]
}

/// Select the best format from a device's advertised capabilities.
/// If `caps` is empty, falls back to `preferred` or MJPEG 1080p60.
pub fn select_best_format(caps: &[FormatCap], preferred: Option<&FormatCap>) -> FormatCap {
    if caps.is_empty() {
        return preferred
            .cloned()
            .unwrap_or_else(|| FormatCap::new(PixelFormat::Mjpeg, 1920, 1080, 60));
    }

    if let Some(pref) = preferred {
        if let Some(exact) = caps.iter().find(|c| *c == pref) {
            return exact.clone();
        }
    }

    for candidate in default_format_fallbacks() {
        if let Some(found) = caps.iter().find(|c| {
            c.format == candidate.format
                && c.width == candidate.width
                && c.height == candidate.height
                && c.fps_rounded() >= candidate.fps_rounded()
        }) {
            return found.clone();
        }
    }

    // Fallback: pick highest format priority, then highest resolution, then highest fps.
    caps.iter()
        .max_by_key(|c| (c.format.priority(), c.width * c.height, c.fps_rounded()))
        .cloned()
        .unwrap_or_else(|| FormatCap::new(PixelFormat::Mjpeg, 1920, 1080, 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_device(id: &str, name: &str, path: &str) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId(id.to_string()),
            kind: DeviceKind::Video,
            name: name.to_string(),
            path: path.to_string(),
            caps: vec![],
            properties: BTreeMap::new(),
        }
    }

    #[test]
    fn prefers_saved_id_then_keyword_then_first() {
        let devices = vec![
            mock_device("cam0", "Integrated Webcam", "/dev/video0"),
            mock_device("cap1", "USB Video", "/dev/video2"),
        ];

        // Keyword match when nothing saved
        let picked = select_preferred_device(&devices, None, None, DEFAULT_CAPTURE_KEYWORDS)
            .expect("should pick a device");
        assert_eq!(picked.id.0, "cap1");

        // Saved ID overrides keyword
        let picked =
            select_preferred_device(&devices, Some("cam0"), None, DEFAULT_CAPTURE_KEYWORDS)
                .expect("should pick saved device");
        assert_eq!(picked.id.0, "cam0");
    }

    #[test]
    fn format_fallback_picks_mjpeg_1080p60_first() {
        let caps = vec![
            FormatCap::new(PixelFormat::Yuy2, 1280, 720, 60),
            FormatCap::new(PixelFormat::Mjpeg, 1920, 1080, 30),
            FormatCap::new(PixelFormat::Mjpeg, 1920, 1080, 60),
        ];
        let best = select_best_format(&caps, None);
        assert_eq!(best, FormatCap::new(PixelFormat::Mjpeg, 1920, 1080, 60));
    }

    #[test]
    fn format_fallback_downgrades_when_1080p60_unavailable() {
        let caps = vec![
            FormatCap::new(PixelFormat::Yuy2, 1280, 720, 60),
            FormatCap::new(PixelFormat::Yuy2, 640, 480, 30),
        ];
        let best = select_best_format(&caps, None);
        assert_eq!(best, FormatCap::new(PixelFormat::Yuy2, 1280, 720, 60));
    }
}
