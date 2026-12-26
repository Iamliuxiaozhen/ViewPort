//! GStreamer capture & playback backend for ViewPort.

pub mod backend;
pub mod devices;
pub mod pipeline;
pub mod platform;

pub use backend::GstBackend;
pub use devices::{create_device_monitor, list_devices, DeviceSnapshot};
pub use pipeline::{AudioPipeline, FpsCounter, VideoPipeline};
