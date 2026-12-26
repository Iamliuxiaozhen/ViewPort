//! Device enumeration and capability parsing via GStreamer `DeviceMonitor`.

use gstreamer as gst;
use gstreamer::prelude::*;
use std::collections::{BTreeMap, HashSet};
use viewport_core::{DeviceId, DeviceInfo, DeviceKind, FormatCap, PixelFormat};

pub struct DeviceSnapshot {
    pub video: Vec<DeviceInfo>,
    pub audio: Vec<DeviceInfo>,
}

/// Create and start a `gst::DeviceMonitor` watching Video/Source and Audio/Source.
pub fn create_device_monitor() -> Result<gst::DeviceMonitor, String> {
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Video/Source"), None);
    monitor.add_filter(Some("Audio/Source"), None);
    monitor
        .start()
        .map_err(|e| format!("failed to start GStreamer DeviceMonitor: {e}"))?;
    Ok(monitor)
}

/// Read the current video and audio capture devices from a running `DeviceMonitor`.
pub fn list_devices(monitor: &gst::DeviceMonitor) -> DeviceSnapshot {
    let mut video = Vec::new();
    let mut audio = Vec::new();

    for device in monitor.devices() {
        let class = device.device_class();
        if class.contains("Video/Source") {
            if let Some(info) = parse_device(&device, DeviceKind::Video) {
                video.push(info);
            }
        } else if class.contains("Audio/Source") {
            if let Some(info) = parse_device(&device, DeviceKind::Audio) {
                audio.push(info);
            }
        }
    }

    DeviceSnapshot { video, audio }
}

fn parse_device(device: &gst::Device, kind: DeviceKind) -> Option<DeviceInfo> {
    let name = device.display_name().to_string();
    let mut props_map = BTreeMap::new();

    if let Some(props) = device.properties() {
        for (k, v) in props.iter() {
            if let Ok(s) = v.get::<String>() {
                props_map.insert(k.to_string(), s);
            } else if let Ok(i) = v.get::<i32>() {
                props_map.insert(k.to_string(), i.to_string());
            } else if let Ok(u) = v.get::<u32>() {
                props_map.insert(k.to_string(), u.to_string());
            }
        }
    }

    // Filter out PipeWire/Pulse monitor sources (loopback of speakers) to avoid echo by default.
    if kind == DeviceKind::Audio {
        let is_monitor = props_map
            .get("device.class")
            .map(|c| c == "monitor")
            .unwrap_or(false)
            || props_map
                .get("node.name")
                .map(|n| n.ends_with(".monitor"))
                .unwrap_or(false)
            || name.to_ascii_lowercase().starts_with("monitor of ");
        if is_monitor {
            return None;
        }
    }

    let path = extract_device_path(&props_map, kind);
    let id = props_map
        .get("object.path")
        .or_else(|| props_map.get("device.path"))
        .or_else(|| props_map.get("node.name"))
        .cloned()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if !path.is_empty() {
                path.clone()
            } else {
                name.clone()
            }
        });

    let caps = if kind == DeviceKind::Video {
        device
            .caps()
            .map(|c| parse_video_caps(&c))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    Some(DeviceInfo {
        id: DeviceId(id),
        kind,
        name,
        path,
        caps,
        properties: props_map,
    })
}

fn extract_device_path(props: &BTreeMap<String, String>, kind: DeviceKind) -> String {
    match kind {
        DeviceKind::Video => props
            .get("api.v4l2.path")
            .or_else(|| props.get("device.path"))
            .or_else(|| props.get("object.path"))
            .cloned()
            .unwrap_or_default(),
        DeviceKind::Audio => props
            .get("node.name")
            .or_else(|| props.get("alsa.id"))
            .or_else(|| props.get("device.path"))
            .cloned()
            .unwrap_or_default(),
    }
}

fn parse_video_caps(caps: &gst::Caps) -> Vec<FormatCap> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();

    for structure in caps.iter() {
        let media = structure.name().as_str();
        let format = if media == "image/jpeg" {
            PixelFormat::Mjpeg
        } else if media == "video/x-raw" {
            match structure.get::<&str>("format").ok() {
                Some("YUY2") => PixelFormat::Yuy2,
                Some("NV12") => PixelFormat::Nv12,
                Some("RGB") | Some("BGR") | Some("RGBx") | Some("BGRx") => PixelFormat::Rgb,
                Some(other) => PixelFormat::Other(other.to_string()),
                None => continue,
            }
        } else {
            continue;
        };

        let Ok(width) = structure.get::<i32>("width") else {
            continue;
        };
        let Ok(height) = structure.get::<i32>("height") else {
            continue;
        };
        if width <= 0 || height <= 0 {
            continue;
        }

        let framerates = extract_framerates(structure);
        for (num, den) in framerates {
            let cap = FormatCap {
                format: format.clone(),
                width: width as u32,
                height: height as u32,
                fps_num: num,
                fps_den: den,
            };
            if seen.insert(cap.clone()) {
                result.push(cap);
            }
        }
    }

    // Sort best formats first: format priority desc, pixels desc, fps desc.
    result.sort_by(|a, b| {
        b.format
            .priority()
            .cmp(&a.format.priority())
            .then_with(|| (b.width * b.height).cmp(&(a.width * a.height)))
            .then_with(|| b.fps_rounded().cmp(&a.fps_rounded()))
    });

    result
}

fn extract_framerates(structure: &gst::StructureRef) -> Vec<(u32, u32)> {
    if let Ok(frac) = structure.get::<gst::Fraction>("framerate") {
        if frac.numer() > 0 && frac.denom() > 0 {
            return vec![(frac.numer() as u32, frac.denom() as u32)];
        }
    }
    if let Ok(list) = structure.get::<gst::List>("framerate") {
        let mut out = Vec::new();
        for item in list.iter() {
            if let Ok(frac) = item.get::<gst::Fraction>() {
                if frac.numer() > 0 && frac.denom() > 0 {
                    out.push((frac.numer() as u32, frac.denom() as u32));
                }
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    if let Ok(range) = structure.get::<gst::FractionRange>("framerate") {
        let max = range.max();
        if max.numer() > 0 && max.denom() > 0 {
            return vec![(max.numer() as u32, max.denom() as u32)];
        }
    }
    vec![(30, 1)]
}
