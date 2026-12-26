# ViewPort

One-click low-latency HDMI capture card viewer built with Rust, GStreamer, and Slint.

## Features (V1)
- Auto-detect USB HDMI capture cards (video & audio) via GStreamer `DeviceMonitor`
- Low-latency video & audio preview in a dedicated sink window
- Automatic format negotiation with fallback (MJPEG 1080p60 → 1080p30 → YUY2 720p60)
- Multi-layer No-Signal detection (replaces garbage/frozen/solid frames with a clean "NO SIGNAL" screen while keeping the window open)
- Hot-plug & automatic reconnect with exponential backoff
- Dual-theme Slint control panel (Light Industrial / Dark Signal Monitor) with live FPS / resolution / state telemetry
- Persistent configuration (`~/.config/viewport/config.toml`) and optional auto-start

## Prerequisites (Ubuntu / Debian)
```bash
sudo apt install \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-plugins-good gstreamer1.0-plugins-bad \
  gstreamer1.0-gl gstreamer1.0-pulseaudio
```

## Build & Run
```bash
cargo run -p viewport-app
```

## Release Packaging
Pushing a version tag (`v*`) or triggering the **Release** GitHub Actions workflow manually builds Linux `x86_64` artifacts (`.AppImage`, `.tar.gz`, `SHA256SUMS.txt`) and publishes a **Draft GitHub Release**:
```bash
git tag v0.1.0
git push origin v0.1.0
```

## License
MIT License — see [LICENSE](LICENSE) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

Made with [Slint](https://slint.dev/).
