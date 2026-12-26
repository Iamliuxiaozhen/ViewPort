//! Core domain types, state machine, device matching, signal analysis, and configuration for ViewPort.

pub mod backend;
pub mod config;
pub mod device;
pub mod signal;
pub mod state;

pub use backend::{Backend, BackendError, Command, Event, StreamConfig, StreamStats, VideoFrame};
pub use config::{
    default_config_path, load_config, load_config_from, save_config, save_config_to, AppConfig,
    ConfigError, ThemeMode,
};
pub use device::{
    default_format_fallbacks, select_best_format, select_preferred_device, DeviceId, DeviceInfo,
    DeviceKind, FormatCap, PixelFormat, DEFAULT_CAPTURE_KEYWORDS,
};
pub use signal::{
    analyze_samples, FrameMetrics, NoSignalReason, SignalAnalyzer, SignalConfig, SignalStatus,
};
pub use state::{BackoffPolicy, StreamKind, StreamState, StreamStateMachine};
