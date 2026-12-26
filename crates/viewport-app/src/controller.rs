//! Application controller bridging UI state, GStreamer backend commands, and persistent config.

use std::sync::Arc;
use tracing::{info, warn};
use viewport_core::{
    load_config, save_config, select_best_format, select_preferred_device, AppConfig, Backend,
    Command, DeviceInfo, FormatCap, StreamConfig, StreamState, ThemeMode, DEFAULT_CAPTURE_KEYWORDS,
};

pub struct AppController {
    pub backend: Arc<dyn Backend>,
    pub config: AppConfig,
    pub video_devices: Vec<DeviceInfo>,
    pub audio_devices: Vec<DeviceInfo>,
    pub format_options: Vec<Option<FormatCap>>, // index 0 = Auto (None), 1.. = explicit caps
    pub selected_video: usize,
    pub selected_audio: usize,
    pub selected_format: usize,
    pub video_state: StreamState,
    pub auto_started: bool,
}

impl AppController {
    pub fn new(backend: Arc<dyn Backend>) -> Self {
        let config = match load_config() {
            Ok(c) => c,
            Err(e) => {
                warn!("Failed to load config, using defaults: {e}");
                AppConfig::default()
            }
        };

        Self {
            backend,
            config,
            video_devices: Vec::new(),
            audio_devices: Vec::new(),
            format_options: vec![None],
            selected_video: 0,
            selected_audio: 0,
            selected_format: 0,
            video_state: StreamState::Idle,
            auto_started: false,
        }
    }

    pub fn persist_config(&self) {
        if let Err(e) = save_config(&self.config) {
            warn!("Failed to save config: {e}");
        }
    }

    pub fn update_devices(&mut self, video: Vec<DeviceInfo>, audio: Vec<DeviceInfo>) {
        self.video_devices = video;
        self.audio_devices = audio;

        self.selected_video = select_preferred_device(
            &self.video_devices,
            self.config.video_device_id.as_deref(),
            self.config.video_device_name.as_deref(),
            DEFAULT_CAPTURE_KEYWORDS,
        )
        .and_then(|d| self.video_devices.iter().position(|x| x.id == d.id))
        .unwrap_or(0);

        self.selected_audio = select_preferred_device(
            &self.audio_devices,
            self.config.audio_device_id.as_deref(),
            self.config.audio_device_name.as_deref(),
            DEFAULT_CAPTURE_KEYWORDS,
        )
        .and_then(|d| self.audio_devices.iter().position(|x| x.id == d.id))
        .unwrap_or(0);

        self.rebuild_format_options();
    }

    pub fn rebuild_format_options(&mut self) {
        let mut opts: Vec<Option<FormatCap>> = vec![None];
        if let Some(dev) = self.video_devices.get(self.selected_video) {
            // Limit dropdown to top 12 distinct formats for clean UX
            for cap in dev.caps.iter().take(12) {
                opts.push(Some(cap.clone()));
            }
        }
        self.format_options = opts;

        self.selected_format = self
            .config
            .preferred_format
            .as_ref()
            .and_then(|pref| {
                self.format_options
                    .iter()
                    .position(|opt| opt.as_ref() == Some(pref))
            })
            .unwrap_or(0);
    }

    pub fn video_labels(&self) -> Vec<String> {
        if self.video_devices.is_empty() {
            vec!["未检测到视频设备".to_string()]
        } else {
            self.video_devices
                .iter()
                .map(DeviceInfo::display_label)
                .collect()
        }
    }

    pub fn audio_labels(&self) -> Vec<String> {
        if self.audio_devices.is_empty() {
            vec!["未检测到音频设备".to_string()]
        } else {
            self.audio_devices
                .iter()
                .map(DeviceInfo::display_label)
                .collect()
        }
    }

    pub fn format_labels(&self) -> Vec<String> {
        self.format_options
            .iter()
            .map(|opt| match opt {
                None => {
                    let auto_cap = self
                        .video_devices
                        .get(self.selected_video)
                        .map(|d| select_best_format(&d.caps, None));
                    match auto_cap {
                        Some(cap) => {
                            format!(
                                "自动 · {} {}",
                                cap.format.as_label(),
                                cap.resolution_label()
                            )
                        }
                        None => "自动 · MJPEG 1920×1080 · 60".to_string(),
                    }
                }
                Some(cap) => format!("{} · {}", cap.format.as_label(), cap.resolution_label()),
            })
            .collect()
    }

    pub fn build_stream_config(&self) -> StreamConfig {
        let video_device = self
            .video_devices
            .get(self.selected_video)
            .map(|d| d.id.clone());
        let audio_device = self
            .audio_devices
            .get(self.selected_audio)
            .map(|d| d.id.clone());
        let preferred_format = self
            .format_options
            .get(self.selected_format)
            .cloned()
            .flatten();

        StreamConfig {
            video_device,
            audio_device,
            preferred_format,
            volume: self.config.volume,
            muted: self.config.muted,
            no_signal_fingerprints: self.config.no_signal_fingerprints.clone(),
        }
    }

    pub fn sync_selected_to_config(&mut self) {
        if let Some(dev) = self.video_devices.get(self.selected_video) {
            self.config.video_device_id = Some(dev.id.0.clone());
            self.config.video_device_name = Some(dev.name.clone());
        }
        if let Some(dev) = self.audio_devices.get(self.selected_audio) {
            self.config.audio_device_id = Some(dev.id.0.clone());
            self.config.audio_device_name = Some(dev.name.clone());
        }
        self.config.preferred_format = self
            .format_options
            .get(self.selected_format)
            .cloned()
            .flatten();
        self.persist_config();
    }

    pub fn start_stream(&self) {
        if self.video_devices.is_empty() {
            return;
        }
        let cfg = self.build_stream_config();
        info!("Starting stream with config: {:?}", cfg);
        let _ = self.backend.send(Command::Start(cfg));
    }

    pub fn stop_stream(&self) {
        info!("Stopping stream");
        let _ = self.backend.send(Command::Stop);
    }

    pub fn toggle_stream(&self) {
        if self.video_state.is_active() {
            self.stop_stream();
        } else {
            self.start_stream();
        }
    }

    pub fn restart_if_active(&self) {
        if self.video_state.is_active() {
            self.start_stream();
        }
    }

    pub fn maybe_auto_start(&mut self) {
        if !self.auto_started && self.config.auto_start && !self.video_devices.is_empty() {
            self.auto_started = true;
            self.start_stream();
        }
    }

    pub fn set_volume_percent(&mut self, percent: f64) {
        let vol = (percent / 100.0).clamp(0.0, 1.0);
        self.config.volume = vol;
        let _ = self.backend.send(Command::SetVolume(vol));
        self.persist_config();
    }

    pub fn toggle_mute(&mut self) -> bool {
        self.config.muted = !self.config.muted;
        let _ = self.backend.send(Command::SetMute(self.config.muted));
        self.persist_config();
        self.config.muted
    }

    pub fn toggle_theme(&mut self) -> ThemeMode {
        self.config.theme = match self.config.theme {
            ThemeMode::Light => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::Light,
        };
        self.persist_config();
        self.config.theme
    }

    pub fn set_auto_start(&mut self, enabled: bool) {
        self.config.auto_start = enabled;
        self.persist_config();
    }

    pub fn record_learned_fingerprint(&mut self, fp: u64) {
        if !self.config.no_signal_fingerprints.contains(&fp) {
            self.config.no_signal_fingerprints.push(fp);
            self.persist_config();
        }
    }
}
