//! Independent low-latency GStreamer video and audio pipelines.

use crate::platform;
use gstreamer as gst;
use gstreamer::prelude::*;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use viewport_core::{FormatCap, PixelFormat, SignalAnalyzer, SignalStatus};

/// Sliding-window FPS counter updated from the video pad probe.
#[derive(Debug)]
pub struct FpsCounter {
    window_start: Instant,
    frames_in_window: u32,
    current_fps: f64,
}

impl Default for FpsCounter {
    fn default() -> Self {
        Self {
            window_start: Instant::now(),
            frames_in_window: 0,
            current_fps: 0.0,
        }
    }
}

impl FpsCounter {
    pub fn tick(&mut self, now: Instant) {
        self.frames_in_window += 1;
        let elapsed = now
            .saturating_duration_since(self.window_start)
            .as_secs_f64();
        if elapsed >= 0.5 {
            self.current_fps = f64::from(self.frames_in_window) / elapsed;
            self.frames_in_window = 0;
            self.window_start = now;
        }
    }

    pub fn fps(&self) -> f64 {
        self.current_fps
    }

    pub fn reset(&mut self) {
        self.window_start = Instant::now();
        self.frames_in_window = 0;
        self.current_fps = 0.0;
    }
}

pub struct VideoPipeline {
    pub pipeline: gst::Pipeline,
    selector: gst::Element,
    live_pad: gst::Pad,
    nosig_pad: gst::Pad,
    pub format: FormatCap,
    pub fps_counter: Arc<Mutex<FpsCounter>>,
    pub signal_analyzer: Arc<Mutex<SignalAnalyzer>>,
}

impl VideoPipeline {
    pub fn build(
        device_path: &str,
        format: FormatCap,
        analyzer: SignalAnalyzer,
        use_test_elements: bool,
    ) -> Result<Self, String> {
        let pe = platform::elements();
        let pipeline = gst::Pipeline::with_name("viewport-video");

        // --- Live branch ---
        let src = if use_test_elements {
            gst::ElementFactory::make("videotestsrc")
                .name("video-src")
                .property("is-live", true)
                .build()
                .map_err(|e| format!("videotestsrc: {e}"))?
        } else {
            let el = gst::ElementFactory::make(pe.video_src)
                .name("video-src")
                .build()
                .map_err(|e| format!("{}: {e}", pe.video_src))?;
            if !device_path.is_empty() && el.find_property(pe.video_device_prop).is_some() {
                el.set_property(pe.video_device_prop, device_path);
            }
            el
        };

        let caps_str = if use_test_elements {
            format!(
                "video/x-raw,width={},height={},framerate={}/{}",
                format.width,
                format.height,
                format.fps_num.max(1),
                format.fps_den.max(1)
            )
        } else {
            build_video_caps_string(&format)
        };
        let caps = caps_str
            .parse::<gst::Caps>()
            .map_err(|e| format!("invalid video caps '{caps_str}': {e}"))?;
        let capsfilter = gst::ElementFactory::make("capsfilter")
            .name("video-caps")
            .property("caps", &caps)
            .build()
            .map_err(|e| format!("capsfilter: {e}"))?;

        let decoder = if !use_test_elements && format.format == PixelFormat::Mjpeg {
            Some(
                gst::ElementFactory::make("jpegdec")
                    .name("mjpeg-dec")
                    .build()
                    .map_err(|e| format!("jpegdec: {e}"))?,
            )
        } else {
            None
        };

        let conv_live = gst::ElementFactory::make("videoconvert")
            .name("conv-live")
            .build()
            .map_err(|e| format!("videoconvert: {e}"))?;

        let probe_node = gst::ElementFactory::make("identity")
            .name("signal-probe")
            .build()
            .map_err(|e| format!("identity: {e}"))?;

        let q_live = make_leaky_video_queue("q-live")?;

        // --- No-Signal placeholder branch (B-style dark monitor) ---
        let nosig_src = gst::ElementFactory::make("videotestsrc")
            .name("nosig-src")
            .property_from_str("pattern", "black")
            .property("is-live", true)
            .build()
            .map_err(|e| format!("nosig videotestsrc: {e}"))?;
        let nosig_caps = "video/x-raw,width=1280,height=720,framerate=15/1"
            .parse::<gst::Caps>()
            .map_err(|e| format!("nosig caps: {e}"))?;
        let nosig_filter = gst::ElementFactory::make("capsfilter")
            .name("nosig-caps")
            .property("caps", &nosig_caps)
            .build()
            .map_err(|e| format!("nosig capsfilter: {e}"))?;
        let textoverlay = gst::ElementFactory::make("textoverlay")
            .name("nosig-text")
            .property("text", "NO SIGNAL\nWAITING FOR INPUT...")
            .property("font-desc", "Monospace Bold 32")
            .property("color", 0xFFFF_B020u32)
            .property("shaded-background", false)
            .property_from_str("halignment", "center")
            .property_from_str("valignment", "center")
            .build()
            .ok();
        let conv_nosig = gst::ElementFactory::make("videoconvert")
            .name("conv-nosig")
            .build()
            .map_err(|e| format!("conv-nosig: {e}"))?;
        let q_nosig = make_leaky_video_queue("q-nosig")?;

        // --- Selector + output sink ---
        let selector = gst::ElementFactory::make("input-selector")
            .name("video-selector")
            .build()
            .map_err(|e| format!("input-selector: {e}"))?;
        let conv_out = gst::ElementFactory::make("videoconvert")
            .name("conv-out")
            .build()
            .map_err(|e| format!("conv-out: {e}"))?;
        let q_out = make_leaky_video_queue("q-out")?;
        let sink = if use_test_elements {
            gst::ElementFactory::make("fakesink")
                .name("video-sink")
                .property("sync", false)
                .build()
                .map_err(|e| format!("fakesink: {e}"))?
        } else {
            let s = platform::make_first_available(pe.video_sinks, "video-sink")?;
            if s.find_property("sync").is_some() {
                s.set_property("sync", false);
            }
            s
        };

        // Add all elements to pipeline
        let mut elements: Vec<&gst::Element> = vec![
            &src,
            &capsfilter,
            &conv_live,
            &probe_node,
            &q_live,
            &nosig_src,
            &nosig_filter,
            &conv_nosig,
            &q_nosig,
            &selector,
            &conv_out,
            &q_out,
            &sink,
        ];
        if let Some(ref dec) = decoder {
            elements.push(dec);
        }
        if let Some(ref ov) = textoverlay {
            elements.push(ov);
        }
        pipeline
            .add_many(&elements)
            .map_err(|e| format!("add video elements: {e}"))?;

        // Link live branch
        if let Some(ref dec) = decoder {
            gst::Element::link_many([&src, &capsfilter, dec, &conv_live, &probe_node, &q_live])
                .map_err(|e| format!("link live MJPEG branch: {e}"))?;
        } else {
            gst::Element::link_many([&src, &capsfilter, &conv_live, &probe_node, &q_live])
                .map_err(|e| format!("link live raw branch: {e}"))?;
        }

        // Link no-signal branch
        if let Some(ref ov) = textoverlay {
            gst::Element::link_many([&nosig_src, &nosig_filter, ov, &conv_nosig, &q_nosig])
                .map_err(|e| format!("link nosig branch with overlay: {e}"))?;
        } else {
            gst::Element::link_many([&nosig_src, &nosig_filter, &conv_nosig, &q_nosig])
                .map_err(|e| format!("link nosig branch: {e}"))?;
        }

        // Link both branches into input-selector
        let live_pad = selector
            .request_pad_simple("sink_%u")
            .ok_or_else(|| "failed to request selector live pad".to_string())?;
        let nosig_pad = selector
            .request_pad_simple("sink_%u")
            .ok_or_else(|| "failed to request selector nosig pad".to_string())?;

        q_live
            .static_pad("src")
            .ok_or_else(|| "q_live has no src pad".to_string())?
            .link(&live_pad)
            .map_err(|e| format!("link q_live -> selector: {e}"))?;
        q_nosig
            .static_pad("src")
            .ok_or_else(|| "q_nosig has no src pad".to_string())?
            .link(&nosig_pad)
            .map_err(|e| format!("link q_nosig -> selector: {e}"))?;

        selector.set_property("active-pad", &live_pad);

        // Link output branch
        gst::Element::link_many([&selector, &conv_out, &q_out, &sink])
            .map_err(|e| format!("link video output branch: {e}"))?;

        // Attach pad probe for FPS and multi-layer No-Signal analysis
        let fps_counter = Arc::new(Mutex::new(FpsCounter::default()));
        let signal_analyzer = Arc::new(Mutex::new(analyzer));
        let fps_clone = Arc::clone(&fps_counter);
        let sig_clone = Arc::clone(&signal_analyzer);

        if let Some(pad) = probe_node.static_pad("src") {
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                let now = Instant::now();
                if let Ok(mut fps) = fps_clone.lock() {
                    fps.tick(now);
                }
                if let Some(gst::PadProbeData::Buffer(ref buffer)) = info.data {
                    if let Ok(map) = buffer.map_readable() {
                        if let Ok(mut sa) = sig_clone.lock() {
                            sa.observe_frame(map.as_slice(), now, false);
                        }
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }

        Ok(Self {
            pipeline,
            selector,
            live_pad,
            nosig_pad,
            format,
            fps_counter,
            signal_analyzer,
        })
    }

    pub fn start(&self) -> Result<(), String> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| format!("failed to start video pipeline: {e}"))?;
        Ok(())
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }

    pub fn set_no_signal(&self, no_signal: bool) {
        let target = if no_signal {
            &self.nosig_pad
        } else {
            &self.live_pad
        };
        self.selector.set_property("active-pad", target);
    }

    pub fn signal_status(&self) -> SignalStatus {
        self.signal_analyzer
            .lock()
            .map(|sa| sa.status())
            .unwrap_or(SignalStatus::HasSignal)
    }
}

pub struct AudioPipeline {
    pub pipeline: gst::Pipeline,
    volume: gst::Element,
}

impl AudioPipeline {
    pub fn build(
        device_path: &str,
        initial_volume: f64,
        initial_mute: bool,
        use_test_elements: bool,
    ) -> Result<Self, String> {
        let pe = platform::elements();
        let pipeline = gst::Pipeline::with_name("viewport-audio");

        let src = if use_test_elements {
            gst::ElementFactory::make("audiotestsrc")
                .name("audio-src")
                .property("is-live", true)
                .build()
                .map_err(|e| format!("audiotestsrc: {e}"))?
        } else {
            let el = gst::ElementFactory::make(pe.audio_src)
                .name("audio-src")
                .build()
                .map_err(|e| format!("{}: {e}", pe.audio_src))?;
            if !device_path.is_empty() && el.find_property(pe.audio_device_prop).is_some() {
                el.set_property(pe.audio_device_prop, device_path);
            }
            platform::configure_low_latency_audio(&el, 20_000, 10_000);
            el
        };

        let queue = gst::ElementFactory::make("queue")
            .name("audio-queue")
            .property_from_str("leaky", "downstream")
            .property("max-size-buffers", 0u32)
            .property("max-size-bytes", 0u32)
            .property("max-size-time", 40_000_000u64)
            .build()
            .map_err(|e| format!("audio queue: {e}"))?;

        let conv = gst::ElementFactory::make("audioconvert")
            .name("audio-conv")
            .build()
            .map_err(|e| format!("audioconvert: {e}"))?;

        let resample = gst::ElementFactory::make("audioresample")
            .name("audio-resample")
            .build()
            .map_err(|e| format!("audioresample: {e}"))?;

        let level = gst::ElementFactory::make("level")
            .name("audio-level")
            .property("post-messages", true)
            .property("interval", 100_000_000u64)
            .build()
            .ok();

        let volume = gst::ElementFactory::make("volume")
            .name("audio-volume")
            .property("volume", initial_volume.clamp(0.0, 1.0))
            .property("mute", initial_mute)
            .build()
            .map_err(|e| format!("volume: {e}"))?;

        let sink = if use_test_elements {
            gst::ElementFactory::make("fakesink")
                .name("audio-sink")
                .property("sync", false)
                .build()
                .map_err(|e| format!("fakesink: {e}"))?
        } else {
            let s = platform::make_first_available(pe.audio_sinks, "audio-sink")?;
            if s.find_property("sync").is_some() {
                s.set_property("sync", false);
            }
            platform::configure_low_latency_audio(&s, 20_000, 10_000);
            s
        };

        let mut elements: Vec<&gst::Element> = vec![&src, &queue, &conv, &resample, &volume, &sink];
        if let Some(ref lvl) = level {
            elements.push(lvl);
        }
        pipeline
            .add_many(&elements)
            .map_err(|e| format!("add audio elements: {e}"))?;

        if let Some(ref lvl) = level {
            gst::Element::link_many([&src, &queue, &conv, &resample, lvl, &volume, &sink])
                .map_err(|e| format!("link audio pipeline with level: {e}"))?;
        } else {
            gst::Element::link_many([&src, &queue, &conv, &resample, &volume, &sink])
                .map_err(|e| format!("link audio pipeline: {e}"))?;
        }

        Ok(Self { pipeline, volume })
    }

    pub fn start(&self) -> Result<(), String> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| format!("failed to start audio pipeline: {e}"))?;
        Ok(())
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }

    pub fn set_volume(&self, value: f64) {
        self.volume.set_property("volume", value.clamp(0.0, 1.0));
    }

    pub fn set_mute(&self, muted: bool) {
        self.volume.set_property("mute", muted);
    }
}

fn make_leaky_video_queue(name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make("queue")
        .name(name)
        .property_from_str("leaky", "downstream")
        .property("max-size-buffers", 1u32)
        .property("max-size-bytes", 0u32)
        .property("max-size-time", 0u64)
        .build()
        .map_err(|e| format!("queue {name}: {e}"))
}

fn build_video_caps_string(format: &FormatCap) -> String {
    let fps_num = format.fps_num.max(1);
    let fps_den = format.fps_den.max(1);
    match &format.format {
        PixelFormat::Mjpeg => format!(
            "image/jpeg,width={},height={},framerate={}/{}",
            format.width, format.height, fps_num, fps_den
        ),
        PixelFormat::Yuy2 => format!(
            "video/x-raw,format=YUY2,width={},height={},framerate={}/{}",
            format.width, format.height, fps_num, fps_den
        ),
        PixelFormat::Nv12 => format!(
            "video/x-raw,format=NV12,width={},height={},framerate={}/{}",
            format.width, format.height, fps_num, fps_den
        ),
        PixelFormat::Rgb => format!(
            "video/x-raw,width={},height={},framerate={}/{}",
            format.width, format.height, fps_num, fps_den
        ),
        PixelFormat::Other(f) => format!(
            "video/x-raw,format={},width={},height={},framerate={}/{}",
            f, format.width, format.height, fps_num, fps_den
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use viewport_core::SignalConfig;

    #[test]
    fn headless_test_video_and_audio_pipelines_run() {
        gst::init().expect("gst::init should succeed");

        let video = VideoPipeline::build(
            "",
            FormatCap::new(PixelFormat::Rgb, 320, 240, 30),
            SignalAnalyzer::new(SignalConfig::default()),
            true,
        )
        .expect("test video pipeline should build");

        let audio =
            AudioPipeline::build("", 0.5, false, true).expect("test audio pipeline should build");

        video.start().expect("video start");
        audio.start().expect("audio start");

        std::thread::sleep(Duration::from_millis(250));

        // Verify switching to No-Signal placeholder works smoothly without errors
        video.set_no_signal(true);
        std::thread::sleep(Duration::from_millis(100));
        video.set_no_signal(false);

        audio.set_volume(0.8);
        audio.set_mute(true);

        video.stop();
        audio.stop();
    }
}
