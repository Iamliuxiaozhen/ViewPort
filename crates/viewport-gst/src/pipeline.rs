//! Independent low-latency GStreamer video (appsink RGB) and audio pipelines.

use crate::platform;
use crossbeam_channel::Sender;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use viewport_core::{Event, FormatCap, PixelFormat, SignalAnalyzer, SignalStatus, VideoFrame};

/// Sliding-window FPS counter updated from the video appsink callback.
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
}

pub struct VideoPipeline {
    pub pipeline: gst::Pipeline,
    pub format: FormatCap,
    pub fps_counter: Arc<Mutex<FpsCounter>>,
    pub signal_analyzer: Arc<Mutex<SignalAnalyzer>>,
}

impl VideoPipeline {
    pub fn build(
        device_path: &str,
        format: FormatCap,
        analyzer: SignalAnalyzer,
        latest_frame: Arc<Mutex<Option<VideoFrame>>>,
        event_tx: Sender<Event>,
        use_test_elements: bool,
    ) -> Result<Self, String> {
        let pe = platform::elements();
        let pipeline = gst::Pipeline::with_name("viewport-video");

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

        let conv = gst::ElementFactory::make("videoconvert")
            .name("video-conv")
            .build()
            .map_err(|e| format!("videoconvert: {e}"))?;

        let q = gst::ElementFactory::make("queue")
            .name("video-queue")
            .property_from_str("leaky", "downstream")
            .property("max-size-buffers", 1u32)
            .property("max-size-bytes", 0u32)
            .property("max-size-time", 0u64)
            .build()
            .map_err(|e| format!("video queue: {e}"))?;

        let rgb_caps = gst_video::VideoCapsBuilder::new()
            .format(gst_video::VideoFormat::Rgb)
            .build();

        let appsink = gst_app::AppSink::builder()
            .name("video-sink")
            .caps(&rgb_caps)
            .drop(true)
            .max_buffers(1)
            .sync(false)
            .build();

        let sink_el: gst::Element = appsink.clone().upcast();

        let mut elements: Vec<&gst::Element> = vec![&src, &capsfilter, &conv, &q, &sink_el];
        if let Some(ref dec) = decoder {
            elements.push(dec);
        }
        pipeline
            .add_many(&elements)
            .map_err(|e| format!("add video elements: {e}"))?;

        if let Some(ref dec) = decoder {
            gst::Element::link_many([&src, &capsfilter, dec, &conv, &q, &sink_el])
                .map_err(|e| format!("link MJPEG video pipeline: {e}"))?;
        } else {
            gst::Element::link_many([&src, &capsfilter, &conv, &q, &sink_el])
                .map_err(|e| format!("link raw video pipeline: {e}"))?;
        }

        let fps_counter = Arc::new(Mutex::new(FpsCounter::default()));
        let signal_analyzer = Arc::new(Mutex::new(analyzer));
        let fps_clone = Arc::clone(&fps_counter);
        let sig_clone = Arc::clone(&signal_analyzer);

        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let caps = sample.caps().ok_or(gst::FlowError::NotNegotiated)?;
                    let info = gst_video::VideoInfo::from_caps(caps)
                        .map_err(|_| gst::FlowError::NotNegotiated)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let vframe = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)
                        .map_err(|_| gst::FlowError::Error)?;

                    let width = vframe.width();
                    let height = vframe.height();
                    let stride = vframe.plane_stride()[0] as usize;
                    let data = vframe.plane_data(0).map_err(|_| gst::FlowError::Error)?;

                    let now = Instant::now();
                    if let Ok(mut fps) = fps_clone.lock() {
                        fps.tick(now);
                    }

                    let is_has_signal = if let Ok(mut sa) = sig_clone.lock() {
                        sa.observe_frame(data, now, false);
                        sa.status() == SignalStatus::HasSignal
                    } else {
                        true
                    };

                    if is_has_signal {
                        let row_bytes = (width as usize) * 3;
                        let rgb = if stride == row_bytes {
                            data[..row_bytes * (height as usize)].to_vec()
                        } else {
                            let mut packed = Vec::with_capacity(row_bytes * (height as usize));
                            for y in 0..(height as usize) {
                                let start = y * stride;
                                packed.extend_from_slice(&data[start..start + row_bytes]);
                            }
                            packed
                        };

                        if let Ok(mut slot) = latest_frame.lock() {
                            let was_empty = slot.is_none();
                            *slot = Some(VideoFrame { width, height, rgb });
                            if was_empty {
                                let _ = event_tx.send(Event::FrameReady);
                            }
                        }
                    }

                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        Ok(Self {
            pipeline,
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
    use crossbeam_channel::unbounded;
    use std::time::Duration;
    use viewport_core::SignalConfig;

    #[test]
    fn headless_appsink_delivers_rgb_frames_and_audio_runs() {
        gst::init().expect("gst::init should succeed");

        let latest_frame = Arc::new(Mutex::new(None));
        let (tx, rx) = unbounded();

        let video = VideoPipeline::build(
            "",
            FormatCap::new(PixelFormat::Rgb, 320, 240, 30),
            SignalAnalyzer::new(SignalConfig::default()),
            Arc::clone(&latest_frame),
            tx,
            true,
        )
        .expect("test video pipeline should build");

        let audio =
            AudioPipeline::build("", 0.5, false, true).expect("test audio pipeline should build");

        video.start().expect("video start");
        audio.start().expect("audio start");

        let event = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("should receive FrameReady event");
        assert!(matches!(event, Event::FrameReady));

        let frame = latest_frame
            .lock()
            .expect("lock")
            .take()
            .expect("latest frame should be populated");
        assert_eq!(frame.width, 320);
        assert_eq!(frame.height, 240);
        assert_eq!(frame.rgb.len(), 320 * 240 * 3);

        audio.set_volume(0.8);
        audio.set_mute(true);

        video.stop();
        audio.stop();
    }
}
