//! Platform-specific GStreamer element names and properties.

use gstreamer as gst;
use gstreamer::prelude::*;

pub struct PlatformElements {
    pub video_src: &'static str,
    pub video_device_prop: &'static str,
    pub audio_src: &'static str,
    pub audio_device_prop: &'static str,
    pub video_sinks: &'static [&'static str],
    pub audio_sinks: &'static [&'static str],
}

#[cfg(target_os = "linux")]
pub fn elements() -> PlatformElements {
    PlatformElements {
        video_src: "v4l2src",
        video_device_prop: "device",
        audio_src: "pulsesrc",
        audio_device_prop: "device",
        video_sinks: &["glimagesink", "autovideosink"],
        audio_sinks: &["pulsesink", "autoaudiosink"],
    }
}

#[cfg(target_os = "windows")]
pub fn elements() -> PlatformElements {
    PlatformElements {
        video_src: "mfvideosrc",
        video_device_prop: "device-path",
        audio_src: "wasapi2src",
        audio_device_prop: "device",
        video_sinks: &["d3d11videosink", "autovideosink"],
        audio_sinks: &["wasapi2sink", "autoaudiosink"],
    }
}

#[cfg(target_os = "macos")]
pub fn elements() -> PlatformElements {
    PlatformElements {
        video_src: "avfvideosrc",
        video_device_prop: "device-index",
        audio_src: "osxaudiosrc",
        audio_device_prop: "unique-id",
        video_sinks: &["glimagesink", "autovideosink"],
        audio_sinks: &["osxaudiosink", "autoaudiosink"],
    }
}

/// Create the first available element from a priority list of factory names.
pub fn make_first_available(candidates: &[&str], name: &str) -> Result<gst::Element, String> {
    for &factory in candidates {
        if let Ok(el) = gst::ElementFactory::make(factory).name(name).build() {
            return Ok(el);
        }
    }
    Err(format!(
        "none of the GStreamer elements {:?} could be created",
        candidates
    ))
}

/// Apply low-latency buffer properties to an audio source or sink if supported.
pub fn configure_low_latency_audio(
    element: &gst::Element,
    buffer_time_us: i64,
    latency_time_us: i64,
) {
    if element.find_property("buffer-time").is_some() {
        element.set_property("buffer-time", buffer_time_us);
    }
    if element.find_property("latency-time").is_some() {
        element.set_property("latency-time", latency_time_us);
    }
}
