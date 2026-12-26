use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Configuration for multi-layer No-Signal detection.
#[derive(Debug, Clone)]
pub struct SignalConfig {
    /// Minimum luma variance below which a frame is considered solid color (black/blue screen).
    pub min_luma_variance: f64,
    /// Number of consecutive identical frame hashes before considering the stream frozen.
    pub frozen_frame_threshold: u32,
    /// Timeout without any frame before declaring no signal.
    pub frame_timeout: Duration,
    /// Consecutive bad frames required to switch to NoSignal (debounce).
    pub debounce_to_no_signal: u32,
    /// Consecutive good frames required to recover to HasSignal (debounce).
    pub debounce_to_signal: u32,
    /// User-learned hashes of known capture-card garbage / color-bar no-signal screens.
    pub known_no_signal_fingerprints: HashSet<u64>,
}

impl Default for SignalConfig {
    fn default() -> Self {
        Self {
            min_luma_variance: 8.0,
            frozen_frame_threshold: 45, // ~0.75s at 60fps
            frame_timeout: Duration::from_secs(3),
            debounce_to_no_signal: 15, // ~0.25s at 60fps
            debounce_to_signal: 10,
            known_no_signal_fingerprints: HashSet::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalStatus {
    HasSignal,
    NoSignal(NoSignalReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoSignalReason {
    HardwareNoSignal,
    SolidColor,
    FrozenFrame,
    KnownGarbagePattern,
    FrameTimeout,
}

#[derive(Debug, Clone, Copy)]
pub struct FrameMetrics {
    pub fingerprint: u64,
    pub luma_variance: f64,
}

/// Compute a lightweight fingerprint (FNV-1a over sampled bytes) and luma variance
/// from a raw grayscale/luma plane or interleaved RGB/YUV byte slice.
pub fn analyze_samples(samples: &[u8]) -> FrameMetrics {
    if samples.is_empty() {
        return FrameMetrics {
            fingerprint: 0,
            luma_variance: 0.0,
        };
    }

    // Sample at most 1024 evenly spaced bytes for O(1) low-latency overhead.
    let step = (samples.len() / 1024).max(1);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut count: f64 = 0.0;
    let mut mean: f64 = 0.0;
    let mut m2: f64 = 0.0;

    for &byte in samples.iter().step_by(step) {
        // Quantize slightly (top 6 bits) so minor JPEG noise doesn't break fingerprint matching.
        let q = byte & 0xFC;
        hash ^= u64::from(q);
        hash = hash.wrapping_mul(0x0100_0000_01b3);

        count += 1.0;
        let x = f64::from(byte);
        let delta = x - mean;
        mean += delta / count;
        let delta2 = x - mean;
        m2 += delta * delta2;
    }

    let variance = if count > 1.0 { m2 / count } else { 0.0 };
    FrameMetrics {
        fingerprint: hash,
        luma_variance: variance,
    }
}

/// Stateful multi-layer signal analyzer with debouncing.
#[derive(Debug, Clone)]
pub struct SignalAnalyzer {
    config: SignalConfig,
    status: SignalStatus,
    last_frame_at: Option<Instant>,
    last_fingerprint: Option<u64>,
    identical_run: u32,
    bad_streak: u32,
    good_streak: u32,
}

impl SignalAnalyzer {
    pub fn new(config: SignalConfig) -> Self {
        Self {
            config,
            status: SignalStatus::HasSignal,
            last_frame_at: None,
            last_fingerprint: None,
            identical_run: 0,
            bad_streak: 0,
            good_streak: 0,
        }
    }

    pub fn status(&self) -> SignalStatus {
        self.status
    }

    pub fn last_fingerprint(&self) -> Option<u64> {
        self.last_fingerprint
    }

    pub fn learn_fingerprint(&mut self, fp: u64) {
        self.config.known_no_signal_fingerprints.insert(fp);
    }

    pub fn reset(&mut self) {
        self.status = SignalStatus::HasSignal;
        self.last_frame_at = None;
        self.last_fingerprint = None;
        self.identical_run = 0;
        self.bad_streak = 0;
        self.good_streak = 0;
    }

    /// Observe a decoded video frame (sampled luma or RGB bytes) with optional hardware hint.
    /// Returns `Some(new_status)` if the debounced signal status changed.
    pub fn observe_frame(
        &mut self,
        samples: &[u8],
        now: Instant,
        hw_no_signal: bool,
    ) -> Option<SignalStatus> {
        self.last_frame_at = Some(now);
        let metrics = analyze_samples(samples);

        if self.last_fingerprint == Some(metrics.fingerprint) {
            self.identical_run = self.identical_run.saturating_add(1);
        } else {
            self.last_fingerprint = Some(metrics.fingerprint);
            self.identical_run = 1;
        }

        let bad_reason = if hw_no_signal {
            Some(NoSignalReason::HardwareNoSignal)
        } else if self
            .config
            .known_no_signal_fingerprints
            .contains(&metrics.fingerprint)
        {
            Some(NoSignalReason::KnownGarbagePattern)
        } else if metrics.luma_variance < self.config.min_luma_variance {
            Some(NoSignalReason::SolidColor)
        } else if self.identical_run >= self.config.frozen_frame_threshold {
            Some(NoSignalReason::FrozenFrame)
        } else {
            None
        };

        let prev = self.status;
        if let Some(reason) = bad_reason {
            self.bad_streak = self.bad_streak.saturating_add(1);
            self.good_streak = 0;
            if self.bad_streak >= self.config.debounce_to_no_signal {
                self.status = SignalStatus::NoSignal(reason);
            }
        } else {
            self.good_streak = self.good_streak.saturating_add(1);
            self.bad_streak = 0;
            if self.good_streak >= self.config.debounce_to_signal {
                self.status = SignalStatus::HasSignal;
            }
        }

        if self.status != prev {
            Some(self.status)
        } else {
            None
        }
    }

    /// Check Layer 3 frame timeout. Returns `Some(SignalStatus::NoSignal(FrameTimeout))` on transition.
    pub fn check_timeout(&mut self, now: Instant) -> Option<SignalStatus> {
        let last = self.last_frame_at?;
        if now.saturating_duration_since(last) >= self.config.frame_timeout {
            let next = SignalStatus::NoSignal(NoSignalReason::FrameTimeout);
            if self.status != next {
                self.status = next;
                self.good_streak = 0;
                return Some(next);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dynamic_frame(seed: u8) -> Vec<u8> {
        (0..2048)
            .map(|i| ((i as u32 * 37 + u32::from(seed) * 19) % 256) as u8)
            .collect()
    }

    #[test]
    fn detects_solid_color_and_recovers() {
        let cfg = SignalConfig {
            debounce_to_no_signal: 3,
            debounce_to_signal: 2,
            ..Default::default()
        };
        let mut analyzer = SignalAnalyzer::new(cfg);
        let t0 = Instant::now();
        let black = vec![16u8; 2048];

        assert_eq!(analyzer.observe_frame(&black, t0, false), None);
        assert_eq!(analyzer.observe_frame(&black, t0, false), None);
        assert_eq!(
            analyzer.observe_frame(&black, t0, false),
            Some(SignalStatus::NoSignal(NoSignalReason::SolidColor))
        );

        let f1 = dynamic_frame(1);
        let f2 = dynamic_frame(2);
        assert_eq!(analyzer.observe_frame(&f1, t0, false), None);
        assert_eq!(
            analyzer.observe_frame(&f2, t0, false),
            Some(SignalStatus::HasSignal)
        );
    }

    #[test]
    fn detects_frozen_frame() {
        let cfg = SignalConfig {
            frozen_frame_threshold: 3,
            debounce_to_no_signal: 2,
            ..Default::default()
        };
        let mut analyzer = SignalAnalyzer::new(cfg);
        let t0 = Instant::now();
        let frame = dynamic_frame(7);

        // Frames 1..2: not frozen yet; frame 3: bad_streak=1; frame 4: bad_streak=2 -> NoSignal
        assert_eq!(analyzer.observe_frame(&frame, t0, false), None);
        assert_eq!(analyzer.observe_frame(&frame, t0, false), None);
        assert_eq!(analyzer.observe_frame(&frame, t0, false), None);
        assert_eq!(
            analyzer.observe_frame(&frame, t0, false),
            Some(SignalStatus::NoSignal(NoSignalReason::FrozenFrame))
        );
    }

    #[test]
    fn detects_learned_garbage_fingerprint() {
        let garbage = dynamic_frame(42);
        let fp = analyze_samples(&garbage).fingerprint;
        let cfg = SignalConfig {
            debounce_to_no_signal: 2,
            ..Default::default()
        };
        let mut analyzer = SignalAnalyzer::new(cfg);
        analyzer.learn_fingerprint(fp);
        let t0 = Instant::now();

        assert_eq!(analyzer.observe_frame(&garbage, t0, false), None);
        assert_eq!(
            analyzer.observe_frame(&garbage, t0, false),
            Some(SignalStatus::NoSignal(NoSignalReason::KnownGarbagePattern))
        );
    }

    #[test]
    fn detects_frame_timeout() {
        let cfg = SignalConfig {
            frame_timeout: Duration::from_secs(3),
            ..Default::default()
        };
        let mut analyzer = SignalAnalyzer::new(cfg);
        let t0 = Instant::now();
        analyzer.observe_frame(&dynamic_frame(1), t0, false);

        assert_eq!(analyzer.check_timeout(t0 + Duration::from_secs(2)), None);
        assert_eq!(
            analyzer.check_timeout(t0 + Duration::from_secs(3)),
            Some(SignalStatus::NoSignal(NoSignalReason::FrameTimeout))
        );
    }
}
