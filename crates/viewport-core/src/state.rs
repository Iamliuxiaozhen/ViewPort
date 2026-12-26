use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StreamKind {
    Video,
    Audio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamState {
    Idle,
    Starting,
    Playing,
    NoSignal,
    Reconnecting { attempt: u32, next_retry_ms: u64 },
    Error(String),
}

impl StreamState {
    pub fn is_active(&self) -> bool {
        !matches!(self, Self::Idle | Self::Error(_))
    }

    pub fn short_code(&self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Starting => "START",
            Self::Playing => "PLAY",
            Self::NoSignal => "NO SIG",
            Self::Reconnecting { .. } => "RECON",
            Self::Error(_) => "ERROR",
        }
    }

    pub fn zh_label(&self) -> &'static str {
        match self {
            Self::Idle => "空闲",
            Self::Starting => "启动中",
            Self::Playing => "播放中",
            Self::NoSignal => "无信号",
            Self::Reconnecting { .. } => "重连中",
            Self::Error(_) => "错误",
        }
    }
}

/// Exponential backoff policy for stream reconnection: 500ms -> 1s -> 2s -> 4s -> 5s (cap).
#[derive(Debug, Clone, Copy)]
pub struct BackoffPolicy {
    pub initial_ms: u64,
    pub max_ms: u64,
}

impl Default for BackoffPolicy {
    fn default() -> Self {
        Self {
            initial_ms: 500,
            max_ms: 5_000,
        }
    }
}

impl BackoffPolicy {
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(10);
        let ms = self
            .initial_ms
            .saturating_mul(1u64 << shift)
            .min(self.max_ms);
        Duration::from_millis(ms)
    }
}

#[derive(Debug, Clone)]
pub struct StreamStateMachine {
    state: StreamState,
    backoff: BackoffPolicy,
}

impl Default for StreamStateMachine {
    fn default() -> Self {
        Self::new(BackoffPolicy::default())
    }
}

impl StreamStateMachine {
    pub fn new(backoff: BackoffPolicy) -> Self {
        Self {
            state: StreamState::Idle,
            backoff,
        }
    }

    pub fn state(&self) -> &StreamState {
        &self.state
    }

    pub fn start(&mut self) -> StreamState {
        self.state = StreamState::Starting;
        self.state.clone()
    }

    pub fn mark_playing(&mut self) -> StreamState {
        self.state = StreamState::Playing;
        self.state.clone()
    }

    pub fn mark_no_signal(&mut self) -> StreamState {
        if matches!(
            self.state,
            StreamState::Starting | StreamState::Playing | StreamState::NoSignal
        ) {
            self.state = StreamState::NoSignal;
        }
        self.state.clone()
    }

    pub fn schedule_reconnect(&mut self) -> (StreamState, Duration) {
        let attempt = match self.state {
            StreamState::Reconnecting { attempt, .. } => attempt.saturating_add(1),
            _ => 1,
        };
        let delay = self.backoff.delay_for_attempt(attempt);
        self.state = StreamState::Reconnecting {
            attempt,
            next_retry_ms: delay.as_millis() as u64,
        };
        (self.state.clone(), delay)
    }

    pub fn fail(&mut self, msg: impl Into<String>) -> StreamState {
        self.state = StreamState::Error(msg.into());
        self.state.clone()
    }

    pub fn stop(&mut self) -> StreamState {
        self.state = StreamState::Idle;
        self.state.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponential_backoff_caps_at_5s() {
        let policy = BackoffPolicy::default();
        assert_eq!(policy.delay_for_attempt(1), Duration::from_millis(500));
        assert_eq!(policy.delay_for_attempt(2), Duration::from_millis(1000));
        assert_eq!(policy.delay_for_attempt(3), Duration::from_millis(2000));
        assert_eq!(policy.delay_for_attempt(4), Duration::from_millis(4000));
        assert_eq!(policy.delay_for_attempt(5), Duration::from_millis(5000));
        assert_eq!(policy.delay_for_attempt(10), Duration::from_millis(5000));
    }

    #[test]
    fn state_machine_transitions() {
        let mut sm = StreamStateMachine::default();
        assert_eq!(sm.state(), &StreamState::Idle);
        sm.start();
        assert_eq!(sm.state(), &StreamState::Starting);
        sm.mark_playing();
        assert_eq!(sm.state(), &StreamState::Playing);
        sm.mark_no_signal();
        assert_eq!(sm.state(), &StreamState::NoSignal);
        let (st, delay) = sm.schedule_reconnect();
        assert_eq!(delay, Duration::from_millis(500));
        assert!(matches!(st, StreamState::Reconnecting { attempt: 1, .. }));
        sm.mark_playing();
        assert_eq!(sm.state(), &StreamState::Playing);
        sm.stop();
        assert_eq!(sm.state(), &StreamState::Idle);
    }
}
