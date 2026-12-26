use crate::device::{DeviceId, DeviceInfo, FormatCap};
use crate::state::{StreamKind, StreamState};
use crossbeam_channel::Receiver;
use thiserror::Error;

#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub video_device: Option<DeviceId>,
    pub audio_device: Option<DeviceId>,
    pub preferred_format: Option<FormatCap>,
    pub volume: f64,
    pub muted: bool,
    pub no_signal_fingerprints: Vec<u64>,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            video_device: None,
            audio_device: None,
            preferred_format: None,
            volume: 0.7,
            muted: false,
            no_signal_fingerprints: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGB8 pixels (`width * height * 3` bytes).
    pub rgb: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    pub fps: f64,
    pub width: u32,
    pub height: u32,
    pub format_label: String,
    pub audio_level: f64,
}

#[derive(Debug, Clone)]
pub enum Command {
    Start(StreamConfig),
    Stop,
    SetVolume(f64),
    SetMute(bool),
    RefreshDevices,
    LearnNoSignalFingerprint,
}

#[derive(Debug, Clone)]
pub enum Event {
    DevicesChanged {
        video: Vec<DeviceInfo>,
        audio: Vec<DeviceInfo>,
    },
    StateChanged {
        stream: StreamKind,
        state: StreamState,
    },
    Stats(StreamStats),
    FrameReady,
    FingerprintLearned(u64),
    Error(String),
}

#[derive(Debug, Error)]
pub enum BackendError {
    #[error("backend initialization failed: {0}")]
    Init(String),
    #[error("device not found: {0}")]
    DeviceNotFound(String),
    #[error("pipeline error: {0}")]
    Pipeline(String),
    #[error("command channel closed")]
    ChannelClosed,
}

pub trait Backend: Send + Sync {
    fn send(&self, cmd: Command) -> Result<(), BackendError>;
    fn events(&self) -> Receiver<Event>;
    fn take_latest_frame(&self) -> Option<VideoFrame>;
}
