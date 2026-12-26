use crate::device::FormatCap;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub video_device_id: Option<String>,
    pub video_device_name: Option<String>,
    pub audio_device_id: Option<String>,
    pub audio_device_name: Option<String>,
    pub preferred_format: Option<FormatCap>,
    pub volume: f64,
    pub muted: bool,
    pub auto_start: bool,
    pub theme: ThemeMode,
    #[serde(default, with = "hex_u64_vec")]
    pub no_signal_fingerprints: Vec<u64>,
}

mod hex_u64_vec {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(values: &[u64], s: S) -> Result<S::Ok, S::Error> {
        let hex_strings: Vec<String> = values.iter().map(|v| format!("{v:016x}")).collect();
        s.collect_seq(hex_strings)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
        let hex_strings = Vec::<String>::deserialize(d)?;
        hex_strings
            .into_iter()
            .map(|h| u64::from_str_radix(h.trim_start_matches("0x"), 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(serde::de::Error::custom)
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            video_device_id: None,
            video_device_name: None,
            audio_device_id: None,
            audio_device_name: None,
            preferred_format: None,
            volume: 0.7,
            muted: false,
            auto_start: false,
            theme: ThemeMode::Light,
            no_signal_fingerprints: Vec::new(),
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("unable to determine config directory")]
    NoConfigDir,
    #[error("failed to read/write config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse config TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("failed to serialize config TOML: {0}")]
    Serialize(#[from] toml::ser::Error),
}

pub fn default_config_path() -> Result<PathBuf, ConfigError> {
    let dirs = ProjectDirs::from("dev", "viewport", "viewport").ok_or(ConfigError::NoConfigDir)?;
    Ok(dirs.config_dir().join("config.toml"))
}

pub fn load_config() -> Result<AppConfig, ConfigError> {
    let path = default_config_path()?;
    load_config_from(&path)
}

pub fn save_config(cfg: &AppConfig) -> Result<(), ConfigError> {
    let path = default_config_path()?;
    save_config_to(&path, cfg)
}

pub fn load_config_from(path: &Path) -> Result<AppConfig, ConfigError> {
    if !path.exists() {
        return Ok(AppConfig::default());
    }
    let raw = fs::read_to_string(path)?;
    let mut cfg: AppConfig = toml::from_str(&raw)?;
    cfg.volume = cfg.volume.clamp(0.0, 1.0);
    Ok(cfg)
}

pub fn save_config_to(path: &Path, cfg: &AppConfig) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let serialized = toml::to_string_pretty(cfg)?;
    fs::write(path, serialized)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::PixelFormat;

    #[test]
    fn config_roundtrip() {
        let dir = std::env::temp_dir().join("viewport_config_test");
        let path = dir.join("config.toml");
        let _ = fs::remove_file(&path);

        let cfg = AppConfig {
            video_device_id: Some("/dev/video2".into()),
            video_device_name: Some("USB Video".into()),
            audio_device_id: Some("alsa_input.usb-MACROSILICON".into()),
            audio_device_name: Some("USB Audio".into()),
            preferred_format: Some(FormatCap::new(PixelFormat::Mjpeg, 1920, 1080, 60)),
            volume: 0.85,
            muted: true,
            auto_start: true,
            theme: ThemeMode::Dark,
            no_signal_fingerprints: vec![0xdead_beef_cafe_babe],
        };

        save_config_to(&path, &cfg).expect("save should succeed");
        let loaded = load_config_from(&path).expect("load should succeed");
        assert_eq!(loaded, cfg);

        let _ = fs::remove_dir_all(&dir);
    }
}
