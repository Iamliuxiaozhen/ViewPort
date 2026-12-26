//! Dedicated worker-thread GStreamer backend managing devices, pipelines, signal status, and reconnection.

use crate::devices::{self, DeviceSnapshot};
use crate::pipeline::{AudioPipeline, VideoPipeline};
use crossbeam_channel::{unbounded, Receiver, Sender};
use gstreamer as gst;
use gstreamer::prelude::*;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};
use viewport_core::{
    select_best_format, Backend, BackendError, Command, Event, SignalAnalyzer, SignalConfig,
    SignalStatus, StreamConfig, StreamKind, StreamState, StreamStateMachine, StreamStats,
    VideoFrame,
};

pub struct GstBackend {
    cmd_tx: Sender<Command>,
    event_rx: Receiver<Event>,
    latest_frame: Arc<Mutex<Option<VideoFrame>>>,
}

impl GstBackend {
    pub fn new() -> Result<Self, BackendError> {
        gst::init().map_err(|e| BackendError::Init(e.to_string()))?;

        let (cmd_tx, cmd_rx) = unbounded();
        let (event_tx, event_rx) = unbounded();
        let latest_frame = Arc::new(Mutex::new(None));
        let worker_frame = Arc::clone(&latest_frame);

        thread::Builder::new()
            .name("viewport-gst-worker".into())
            .spawn(move || {
                let mut worker = Worker::new(cmd_rx, event_tx, worker_frame);
                worker.run();
            })
            .map_err(|e| BackendError::Init(format!("spawn worker thread: {e}")))?;

        Ok(Self {
            cmd_tx,
            event_rx,
            latest_frame,
        })
    }
}

impl Backend for GstBackend {
    fn send(&self, cmd: Command) -> Result<(), BackendError> {
        self.cmd_tx
            .send(cmd)
            .map_err(|_| BackendError::ChannelClosed)
    }

    fn events(&self) -> Receiver<Event> {
        self.event_rx.clone()
    }

    fn take_latest_frame(&self) -> Option<VideoFrame> {
        self.latest_frame.lock().ok().and_then(|mut f| f.take())
    }
}

struct Worker {
    cmd_rx: Receiver<Command>,
    event_tx: Sender<Event>,
    latest_frame: Arc<Mutex<Option<VideoFrame>>>,
    monitor: Option<gst::DeviceMonitor>,
    devices: DeviceSnapshot,
    active_config: Option<StreamConfig>,
    video: Option<VideoPipeline>,
    audio: Option<AudioPipeline>,
    video_sm: StreamStateMachine,
    audio_sm: StreamStateMachine,
    video_retry_at: Option<Instant>,
    audio_retry_at: Option<Instant>,
    last_signal_status: SignalStatus,
    last_stats_emit: Instant,
    audio_level: f64,
}

impl Worker {
    fn new(
        cmd_rx: Receiver<Command>,
        event_tx: Sender<Event>,
        latest_frame: Arc<Mutex<Option<VideoFrame>>>,
    ) -> Self {
        let monitor = match devices::create_device_monitor() {
            Ok(m) => Some(m),
            Err(e) => {
                warn!("DeviceMonitor unavailable: {e}");
                let _ = event_tx.send(Event::Error(e));
                None
            }
        };
        let snapshot = monitor
            .as_ref()
            .map(devices::list_devices)
            .unwrap_or(DeviceSnapshot {
                video: Vec::new(),
                audio: Vec::new(),
            });

        let _ = event_tx.send(Event::DevicesChanged {
            video: snapshot.video.clone(),
            audio: snapshot.audio.clone(),
        });

        Self {
            cmd_rx,
            event_tx,
            latest_frame,
            monitor,
            devices: snapshot,
            active_config: None,
            video: None,
            audio: None,
            video_sm: StreamStateMachine::default(),
            audio_sm: StreamStateMachine::default(),
            video_retry_at: None,
            audio_retry_at: None,
            last_signal_status: SignalStatus::HasSignal,
            last_stats_emit: Instant::now(),
            audio_level: 0.0,
        }
    }

    fn run(&mut self) {
        let tick = Duration::from_millis(40);
        loop {
            match self.cmd_rx.recv_timeout(tick) {
                Ok(cmd) => self.handle_command(cmd),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    self.stop_all();
                    if let Some(m) = self.monitor.take() {
                        m.stop();
                    }
                    break;
                }
            }

            self.poll_device_monitor();
            self.poll_video_bus();
            self.poll_audio_bus();
            self.poll_signal_and_stats();
            self.poll_reconnects();
        }
    }

    fn handle_command(&mut self, cmd: Command) {
        match cmd {
            Command::Start(cfg) => {
                self.stop_all();
                self.active_config = Some(cfg);
                self.start_video();
                self.start_audio();
            }
            Command::Stop => {
                self.stop_all();
                self.active_config = None;
            }
            Command::SetVolume(v) => {
                if let Some(ref mut cfg) = self.active_config {
                    cfg.volume = v.clamp(0.0, 1.0);
                }
                if let Some(ref audio) = self.audio {
                    audio.set_volume(v);
                }
            }
            Command::SetMute(m) => {
                if let Some(ref mut cfg) = self.active_config {
                    cfg.muted = m;
                }
                if let Some(ref audio) = self.audio {
                    audio.set_mute(m);
                }
            }
            Command::RefreshDevices => {
                self.refresh_devices();
            }
            Command::LearnNoSignalFingerprint => {
                if let Some(ref video) = self.video {
                    if let Ok(mut sa) = video.signal_analyzer.lock() {
                        if let Some(fp) = sa.last_fingerprint() {
                            sa.learn_fingerprint(fp);
                            if let Some(ref mut cfg) = self.active_config {
                                if !cfg.no_signal_fingerprints.contains(&fp) {
                                    cfg.no_signal_fingerprints.push(fp);
                                }
                            }
                            let _ = self.event_tx.send(Event::FingerprintLearned(fp));
                        }
                    }
                }
            }
        }
    }

    fn refresh_devices(&mut self) {
        if let Some(ref m) = self.monitor {
            self.devices = devices::list_devices(m);
            let _ = self.event_tx.send(Event::DevicesChanged {
                video: self.devices.video.clone(),
                audio: self.devices.audio.clone(),
            });
        }
    }

    fn start_video(&mut self) {
        let Some(cfg) = self.active_config.clone() else {
            return;
        };
        let Some(dev_id) = cfg.video_device.as_ref() else {
            return;
        };

        let Some(dev) = self
            .devices
            .video
            .iter()
            .find(|d| &d.id == dev_id || d.path == dev_id.0)
            .cloned()
        else {
            self.schedule_video_reconnect();
            return;
        };

        let st = self.video_sm.start();
        self.emit_state(StreamKind::Video, st);

        let format = select_best_format(&dev.caps, cfg.preferred_format.as_ref());
        let sig_cfg = SignalConfig {
            known_no_signal_fingerprints: cfg
                .no_signal_fingerprints
                .iter()
                .copied()
                .collect::<HashSet<_>>(),
            ..Default::default()
        };
        let analyzer = SignalAnalyzer::new(sig_cfg);

        match VideoPipeline::build(
            &dev.path,
            format,
            analyzer,
            Arc::clone(&self.latest_frame),
            self.event_tx.clone(),
            false,
        ) {
            Ok(vp) => {
                if let Err(e) = vp.start() {
                    warn!("video pipeline start failed: {e}");
                    vp.stop();
                    let _ = self.event_tx.send(Event::Error(e));
                    self.schedule_video_reconnect();
                    return;
                }
                self.last_signal_status = SignalStatus::HasSignal;
                self.video = Some(vp);
                self.video_retry_at = None;
                let st = self.video_sm.mark_playing();
                self.emit_state(StreamKind::Video, st);
            }
            Err(e) => {
                warn!("video pipeline build failed: {e}");
                let _ = self.event_tx.send(Event::Error(e));
                self.schedule_video_reconnect();
            }
        }
    }

    fn start_audio(&mut self) {
        let Some(cfg) = self.active_config.clone() else {
            return;
        };
        let Some(dev_id) = cfg.audio_device.as_ref() else {
            return;
        };

        let Some(dev) = self
            .devices
            .audio
            .iter()
            .find(|d| &d.id == dev_id || d.path == dev_id.0)
            .cloned()
        else {
            self.schedule_audio_reconnect();
            return;
        };

        let st = self.audio_sm.start();
        self.emit_state(StreamKind::Audio, st);

        match AudioPipeline::build(&dev.path, cfg.volume, cfg.muted, false) {
            Ok(ap) => {
                if let Err(e) = ap.start() {
                    warn!("audio pipeline start failed: {e}");
                    ap.stop();
                    self.schedule_audio_reconnect();
                    return;
                }
                self.audio = Some(ap);
                self.audio_retry_at = None;
                let st = self.audio_sm.mark_playing();
                self.emit_state(StreamKind::Audio, st);
            }
            Err(e) => {
                warn!("audio pipeline build failed: {e}");
                self.schedule_audio_reconnect();
            }
        }
    }

    fn stop_all(&mut self) {
        if let Some(vp) = self.video.take() {
            vp.stop();
        }
        if let Some(ap) = self.audio.take() {
            ap.stop();
        }
        self.video_retry_at = None;
        self.audio_retry_at = None;
        self.audio_level = 0.0;
        let vst = self.video_sm.stop();
        let ast = self.audio_sm.stop();
        self.emit_state(StreamKind::Video, vst);
        self.emit_state(StreamKind::Audio, ast);
    }

    fn schedule_video_reconnect(&mut self) {
        if let Some(vp) = self.video.take() {
            vp.stop();
        }
        let (st, delay) = self.video_sm.schedule_reconnect();
        self.video_retry_at = Some(Instant::now() + delay);
        self.emit_state(StreamKind::Video, st);
    }

    fn schedule_audio_reconnect(&mut self) {
        if let Some(ap) = self.audio.take() {
            ap.stop();
        }
        self.audio_level = 0.0;
        let (st, delay) = self.audio_sm.schedule_reconnect();
        self.audio_retry_at = Some(Instant::now() + delay);
        self.emit_state(StreamKind::Audio, st);
    }

    fn poll_device_monitor(&mut self) {
        let Some(ref m) = self.monitor else {
            return;
        };
        let bus = m.bus();
        let mut changed = false;
        let mut added = false;

        while let Some(msg) = bus.pop() {
            match msg.view() {
                gst::MessageView::DeviceAdded(_) => {
                    changed = true;
                    added = true;
                }
                gst::MessageView::DeviceRemoved(_) => {
                    changed = true;
                }
                _ => {}
            }
        }

        if changed {
            info!("GStreamer DeviceMonitor detected device change");
            self.refresh_devices();
            // Trigger immediate reconnect when a device is plugged back in.
            if added {
                if self.video_retry_at.is_some() {
                    self.video_retry_at = Some(Instant::now());
                }
                if self.audio_retry_at.is_some() {
                    self.audio_retry_at = Some(Instant::now());
                }
            }
        }
    }

    fn poll_video_bus(&mut self) {
        let bus = match self.video.as_ref().and_then(|v| v.pipeline.bus()) {
            Some(b) => b,
            None => return,
        };

        let mut window_closed = false;
        let mut needs_reconnect = false;

        while let Some(msg) = bus.pop() {
            match msg.view() {
                gst::MessageView::Error(err) => {
                    let msg_text = err.error().to_string();
                    let lower = msg_text.to_ascii_lowercase();
                    if lower.contains("window was closed") || lower.contains("output window") {
                        info!("Video sink window closed by user");
                        window_closed = true;
                    } else {
                        warn!("Video bus error: {msg_text} ({:?})", err.debug());
                        let _ = self.event_tx.send(Event::Error(msg_text));
                        needs_reconnect = true;
                    }
                }
                gst::MessageView::Eos(_) => {
                    debug!("Video bus EOS");
                    needs_reconnect = true;
                }
                _ => {}
            }
        }

        if window_closed {
            self.stop_all();
            self.active_config = None;
        } else if needs_reconnect && self.active_config.is_some() {
            self.schedule_video_reconnect();
        }
    }

    fn poll_audio_bus(&mut self) {
        let bus = match self.audio.as_ref().and_then(|a| a.pipeline.bus()) {
            Some(b) => b,
            None => return,
        };

        let mut needs_reconnect = false;

        while let Some(msg) = bus.pop() {
            match msg.view() {
                gst::MessageView::Element(el) => {
                    if let Some(s) = el.structure() {
                        if s.name() == "level" {
                            if let Ok(rms) = s.get::<gst::glib::ValueArray>("rms") {
                                if let Some(db) =
                                    rms.iter().next().and_then(|v| v.get::<f64>().ok())
                                {
                                    // Map -60 dB .. 0 dB -> 0.0 .. 1.0
                                    self.audio_level = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
                                }
                            }
                        }
                    }
                }
                gst::MessageView::Error(err) => {
                    warn!("Audio bus error: {} ({:?})", err.error(), err.debug());
                    needs_reconnect = true;
                }
                gst::MessageView::Eos(_) => {
                    needs_reconnect = true;
                }
                _ => {}
            }
        }

        if needs_reconnect && self.active_config.is_some() {
            self.schedule_audio_reconnect();
        }
    }

    fn poll_signal_and_stats(&mut self) {
        let now = Instant::now();
        if let Some(ref vp) = self.video {
            if let Ok(mut sa) = vp.signal_analyzer.lock() {
                sa.check_timeout(now);
            }
            let current_status = vp.signal_status();
            if current_status != self.last_signal_status {
                self.last_signal_status = current_status;
                match current_status {
                    SignalStatus::NoSignal(reason) => {
                        info!("Video entered NoSignal ({reason:?})");
                        let st = self.video_sm.mark_no_signal();
                        self.emit_state(StreamKind::Video, st);
                    }
                    SignalStatus::HasSignal => {
                        info!("Video signal recovered");
                        let st = self.video_sm.mark_playing();
                        self.emit_state(StreamKind::Video, st);
                    }
                }
            }

            if now.saturating_duration_since(self.last_stats_emit) >= Duration::from_millis(250) {
                self.last_stats_emit = now;
                let fps = vp.fps_counter.lock().map(|f| f.fps()).unwrap_or(0.0);
                let _ = self.event_tx.send(Event::Stats(StreamStats {
                    fps,
                    width: vp.format.width,
                    height: vp.format.height,
                    format_label: vp.format.format.as_label().to_string(),
                    audio_level: self.audio_level,
                }));
            }
        }
    }

    fn poll_reconnects(&mut self) {
        let now = Instant::now();
        if let Some(at) = self.video_retry_at {
            if now >= at {
                self.video_retry_at = None;
                self.start_video();
            }
        }
        if let Some(at) = self.audio_retry_at {
            if now >= at {
                self.audio_retry_at = None;
                self.start_audio();
            }
        }
    }

    fn emit_state(&self, stream: StreamKind, state: StreamState) {
        let _ = self.event_tx.send(Event::StateChanged { stream, state });
    }
}
