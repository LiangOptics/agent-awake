//! 滑动窗口占空比 + 滞回滤波器与探针健康状态。
//! 移植自 Agent Power Guard (`src/signal.rs`, Copyright (c) 2026 Agent Power Guard, MIT License)。

use std::collections::VecDeque;

/// 硬件/系统探针健康状态，避免探测不可用时静默误判。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProbeHealth {
    #[default]
    Available,
    Unavailable(String),
}

impl ProbeHealth {
    pub fn is_available(&self) -> bool {
        matches!(self, ProbeHealth::Available)
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            ProbeHealth::Available => None,
            ProbeHealth::Unavailable(r) => Some(r.as_str()),
        }
    }
}

/// 滑动窗口滞回滤波状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignalState {
    #[default]
    Quiet,
    Pending,
    Busy,
}

impl SignalState {
    pub fn is_blocking(self) -> bool {
        matches!(self, SignalState::Busy)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignalFilterConfig {
    pub window_secs: u32,
    pub busy_on: u32,
    pub quiet_off: u32,
}

impl SignalFilterConfig {
    pub fn new(window_secs: u32, busy_on: u32, quiet_off: u32) -> Self {
        let w = window_secs.max(1);
        let on = busy_on.clamp(1, w);
        let off = quiet_off.min(on.saturating_sub(1));
        Self {
            window_secs: w,
            busy_on: on,
            quiet_off: off,
        }
    }
}

/// 滚动窗口占空比与滞回滤波器：单次 1 秒瞬时尖峰不会误触发 Busy，持续突发工作可稳定锁存。
#[derive(Debug, Clone, Default)]
pub struct SignalFilter {
    window: VecDeque<bool>,
    busy: bool,
    last_state: SignalState,
    above_count: u32,
}

impl SignalFilter {
    pub fn update(&mut self, exceeded_threshold: bool, cfg: SignalFilterConfig) -> SignalState {
        let w = cfg.window_secs.max(1) as usize;
        let busy_on = cfg.busy_on.clamp(1, w as u32);
        let quiet_off = cfg.quiet_off.min(busy_on.saturating_sub(1));

        self.window.push_back(exceeded_threshold);
        while self.window.len() > w {
            self.window.pop_front();
        }

        let above = self.window.iter().filter(|&&b| b).count() as u32;
        self.above_count = above;

        if self.busy {
            if above <= quiet_off {
                self.busy = false;
            }
        } else if above >= busy_on {
            self.busy = true;
        }

        self.last_state = if self.busy {
            SignalState::Busy
        } else if above > 0 {
            SignalState::Pending
        } else {
            SignalState::Quiet
        };
        self.last_state
    }

    pub fn reset(&mut self) {
        self.window.clear();
        self.busy = false;
        self.last_state = SignalState::Quiet;
        self.above_count = 0;
    }

    pub fn state(&self) -> SignalState {
        self.last_state
    }

    pub fn is_blocking(&self) -> bool {
        self.busy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_brief_spikes_and_latches_sustained_activity() {
        let mut f = SignalFilter::default();
        let cfg = SignalFilterConfig::new(15, 8, 2);
        assert_eq!(f.update(true, cfg), SignalState::Pending);
        assert!(!f.is_blocking());
        for tick in 0..30 {
            let st = f.update(tick % 10 == 0, cfg);
            assert_ne!(st, SignalState::Busy);
        }
        for tick in 0..16 {
            f.update(tick % 2 == 0, cfg);
        }
        assert_eq!(f.state(), SignalState::Busy);
        for _ in 0..15 {
            f.update(false, cfg);
        }
        assert_eq!(f.state(), SignalState::Quiet);
    }
}
