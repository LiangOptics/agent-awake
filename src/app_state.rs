//! UI 只读状态视图、CLI 状态文本格式化与纯 UI 侧最近事件追踪器。
//! 本模块只读取 `StatusSnapshot`，绝不修改任何核心业务逻辑。

use crate::models::{
    format_local_time, PendingResume, QuotaWaitMode, ResumeStatus, StatusSnapshot, TrayColor,
};
use std::collections::VecDeque;
use std::sync::Arc;

/// 供守护进程回调获取最新状态快照的只读提供器。
pub type SnapshotProvider = Arc<dyn Fn() -> StatusSnapshot + Send + Sync>;

/// 最近事件级别（用于主窗口“最近事件 / 诊断”彩色状态点）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventLevel {
    Success,
    Info,
    Warn,
    Error,
}

/// 主窗口展示的轻量事件记录（由 UI 侧对相邻快照 diff 自动生成，不侵入核心业务状态机）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentEvent {
    pub time_label: String,
    pub category: &'static str,
    pub message: String,
    pub level: EventLevel,
}

/// 纯 UI 侧事件历史追踪器（最多保留最近 6 条关键状态变更）。
pub struct UiEventTracker {
    events: VecDeque<RecentEvent>,
    max_items: usize,
    initialized: bool,
    last_preventing: bool,
    last_paused: bool,
    last_codex_state: String,
    last_agy_state: String,
    last_pending_count: usize,
    last_auto_resume: bool,
    last_wait_mode: QuotaWaitMode,
    last_error: Option<String>,
    last_wake: Option<String>,
}

impl Default for UiEventTracker {
    fn default() -> Self {
        Self::new(6)
    }
}

impl UiEventTracker {
    pub fn new(max_items: usize) -> Self {
        Self {
            events: VecDeque::with_capacity(max_items + 2),
            max_items,
            initialized: false,
            last_preventing: false,
            last_paused: false,
            last_codex_state: String::new(),
            last_agy_state: String::new(),
            last_pending_count: 0,
            last_auto_resume: true,
            last_wait_mode: QuotaWaitMode::EnergySaving,
            last_error: None,
            last_wake: None,
        }
    }

    pub fn push(
        &mut self,
        time_label: String,
        category: &'static str,
        message: String,
        level: EventLevel,
    ) {
        if let Some(front) = self.events.front() {
            if front.category == category && front.message == message {
                return;
            }
        }
        self.events.push_front(RecentEvent {
            time_label,
            category,
            message,
            level,
        });
        while self.events.len() > self.max_items {
            self.events.pop_back();
        }
    }

    pub fn push_action_feedback(&mut self, ts: f64, message: impl Into<String>, level: EventLevel) {
        self.push(short_time(ts), "操作", message.into(), level);
    }

    /// 对比最新只读快照，自动提炼状态切换、唤醒、错误与恢复队列变化。
    pub fn observe(&mut self, snap: &StatusSnapshot) -> bool {
        let t = short_time(snap.updated_at);
        let pending_count = active_pending_resumes(snap).len();
        let before_len = self.events.len();
        let before_head = self.events.front().cloned();

        if !self.initialized {
            self.initialized = true;
            self.last_preventing = snap.preventing_sleep;
            self.last_paused = snap.power_paused;
            self.last_codex_state = snap.codex.state_label.clone();
            self.last_agy_state = snap.antigravity.state_label.clone();
            self.last_pending_count = pending_count;
            self.last_auto_resume = snap.auto_resume_enabled;
            self.last_wait_mode = snap.quota_wait_mode;
            self.last_error = snap.last_error.clone();
            self.last_wake = snap.last_wake_source.clone();

            let init_msg = if snap.preventing_sleep {
                format!("已启动监控 · {}", snap.prevent_reason)
            } else {
                "已启动监控 · 当前全部空闲，允许系统自动睡眠".to_string()
            };
            self.push(
                t.clone(),
                "状态",
                init_msg,
                if snap.preventing_sleep {
                    EventLevel::Success
                } else {
                    EventLevel::Info
                },
            );
            if let Some(wake) = &snap.last_wake_source {
                self.push(t.clone(), "定时唤醒", wake.clone(), EventLevel::Info);
            }
            if let Some(err) = &snap.last_error {
                self.push(t, "异常", err.clone(), EventLevel::Error);
            }
            return true;
        }

        if snap.power_paused != self.last_paused {
            self.last_paused = snap.power_paused;
            self.push(
                t.clone(),
                "防睡眠",
                if snap.power_paused {
                    "已手动暂停防睡眠保护".to_string()
                } else {
                    "已恢复防睡眠保护".to_string()
                },
                if snap.power_paused {
                    EventLevel::Warn
                } else {
                    EventLevel::Success
                },
            );
        } else if snap.preventing_sleep != self.last_preventing {
            self.last_preventing = snap.preventing_sleep;
            self.push(
                t.clone(),
                "防睡眠",
                if snap.preventing_sleep {
                    format!("阻止自动睡眠：{}", snap.prevent_reason)
                } else {
                    "已释放防睡眠，恢复系统原有睡眠策略".to_string()
                },
                if snap.preventing_sleep {
                    EventLevel::Success
                } else {
                    EventLevel::Info
                },
            );
        }

        if snap.codex.state_label != self.last_codex_state {
            let prev =
                std::mem::replace(&mut self.last_codex_state, snap.codex.state_label.clone());
            self.push(
                t.clone(),
                "状态",
                format!("Codex：{} → {}", prev, snap.codex.state_label),
                if snap.codex.running {
                    EventLevel::Success
                } else {
                    EventLevel::Info
                },
            );
        }

        if snap.antigravity.state_label != self.last_agy_state {
            let prev = std::mem::replace(
                &mut self.last_agy_state,
                snap.antigravity.state_label.clone(),
            );
            self.push(
                t.clone(),
                "状态",
                format!("Antigravity：{} → {}", prev, snap.antigravity.state_label),
                if snap.antigravity.running {
                    EventLevel::Success
                } else {
                    EventLevel::Info
                },
            );
        }

        if pending_count != self.last_pending_count {
            let prev = self.last_pending_count;
            self.last_pending_count = pending_count;
            let msg = if pending_count > prev {
                format!("已登记待恢复任务（当前共 {pending_count} 个）")
            } else if pending_count == 0 {
                "待恢复任务队列已清空".to_string()
            } else {
                format!("待恢复任务更新为 {pending_count} 个")
            };
            self.push(
                t.clone(),
                "定时唤醒",
                msg,
                if pending_count > 0 {
                    EventLevel::Warn
                } else {
                    EventLevel::Success
                },
            );
        }

        if snap.auto_resume_enabled != self.last_auto_resume {
            self.last_auto_resume = snap.auto_resume_enabled;
            self.push(
                t.clone(),
                "操作",
                if snap.auto_resume_enabled {
                    "已启用额度恢复自动续跑".to_string()
                } else {
                    "已关闭额度恢复自动续跑".to_string()
                },
                EventLevel::Info,
            );
        }

        if snap.quota_wait_mode != self.last_wait_mode {
            self.last_wait_mode = snap.quota_wait_mode;
            self.push(
                t.clone(),
                "操作",
                format!("已切换为 {}", snap.quota_wait_mode.label_zh()),
                EventLevel::Info,
            );
        }

        if snap.last_wake_source != self.last_wake {
            self.last_wake = snap.last_wake_source.clone();
            if let Some(wake) = &snap.last_wake_source {
                self.push(t.clone(), "定时唤醒", wake.clone(), EventLevel::Info);
            }
        }

        if snap.last_error != self.last_error {
            self.last_error = snap.last_error.clone();
            if let Some(err) = &snap.last_error {
                self.push(t, "异常", err.clone(), EventLevel::Error);
            }
        }

        self.events.len() != before_len || self.events.front() != before_head.as_ref()
    }

    pub fn items(&self) -> &VecDeque<RecentEvent> {
        &self.events
    }
}

/// 过滤出需要展示的待恢复或需手动处理的续跑条目。
pub fn active_pending_resumes(snap: &StatusSnapshot) -> Vec<&PendingResume> {
    snap.pending_resumes
        .iter()
        .filter(|r| r.status.is_pending() || r.status == ResumeStatus::ManualOnly)
        .collect()
}

/// 当前是否存在可立即触发自动重试的任务。
pub fn has_retryable_resume(snap: &StatusSnapshot) -> bool {
    snap.pending_resumes
        .iter()
        .any(|r| r.can_auto_resume && (r.status.is_pending() || r.status == ResumeStatus::Failed))
}

/// 紧凑的 `HH:MM:SS` 本地时间标签。
pub fn short_time(seconds: f64) -> String {
    let full = format_local_time(seconds);
    full.split_whitespace().nth(1).unwrap_or(&full).to_string()
}

/// 总状态语义短标签（用于现代界面顶部徽章与总览卡片）。
pub fn overall_status_badge(snap: &StatusSnapshot) -> &'static str {
    if snap.power_paused {
        return "保护已暂停";
    }
    match snap.tray_color {
        TrayColor::Green => "运行中 · 阻止睡眠",
        TrayColor::Gray => "空闲 · 允许睡眠",
        TrayColor::Yellow => "额度暂停 · 等待恢复",
        TrayColor::Red => "检测或恢复异常",
    }
}

/// 格式化 CLI 与旧版窗口共用的简体中文状态文本（保持 100% 兼容）。
pub fn format_status_text(snap: &StatusSnapshot) -> String {
    let mut s = String::new();
    s.push_str(&format!("Agent Awake v{}\r\n", snap.version));
    s.push_str("==============================================\r\n");
    s.push_str(&format!(
        "Codex 当前状态：{}（有效任务 {}，Hooks：{}）\r\n",
        snap.codex.state_label,
        snap.codex.active_task_count,
        if snap.codex.hooks_installed {
            "已安装"
        } else {
            "未安装"
        }
    ));
    s.push_str(&format!(
        "Antigravity 当前状态：{}（有效任务 {}，Hooks：{}）\r\n",
        snap.antigravity.state_label,
        snap.antigravity.active_task_count,
        if snap.antigravity.hooks_installed {
            "已安装"
        } else {
            "未安装"
        }
    ));
    s.push_str(&format!(
        "当前有效任务数量：{}\r\n",
        snap.total_active_tasks
    ));
    s.push_str(&format!(
        "当前是否阻止睡眠：{}\r\n",
        if snap.preventing_sleep {
            "是（仅阻止系统自动睡眠，允许息屏与锁屏）"
        } else {
            "否（已恢复 Windows 原有睡眠策略）"
        }
    ));
    s.push_str(&format!("阻止睡眠原因：{}\r\n", snap.prevent_reason));
    s.push_str(&format!(
        "当前任务检测来源：{}\r\n",
        if snap.detection_sources.is_empty() {
            "无".to_string()
        } else {
            snap.detection_sources.join("、")
        }
    ));

    let pending = active_pending_resumes(snap);
    s.push_str("----------------------------------------------\r\n");
    s.push_str(&format!(
        "是否存在待恢复任务：{}\r\n",
        if pending.is_empty() {
            "否".to_string()
        } else {
            format!("是（{} 个）", pending.len())
        }
    ));
    s.push_str(&format!(
        "预计恢复时间：{}\r\n",
        snap.next_resume_at
            .map(format_local_time)
            .unwrap_or_else(|| "无".to_string())
    ));
    s.push_str(&format!(
        "自动续跑是否启用：{}\r\n",
        if snap.auto_resume_enabled {
            "已启用"
        } else {
            "已关闭"
        }
    ));
    s.push_str(&format!(
        "当前额度等待模式：{}\r\n",
        snap.quota_wait_mode.label_zh()
    ));
    s.push_str(&format!(
        "最近错误或异常：{}\r\n",
        snap.last_error.as_deref().unwrap_or("无")
    ));
    if let Some(wake) = &snap.last_wake_source {
        s.push_str(&format!("最近唤醒记录：{wake}\r\n"));
    }

    if !snap.tasks.is_empty() {
        s.push_str("\r\n[当前活跃任务明细]\r\n");
        for t in &snap.tasks {
            s.push_str(&format!(
                " - [{}] {} | 状态：{} | 来源：{}\r\n",
                t.agent.display_zh(),
                t.title,
                t.state.label_zh(),
                t.source.label_zh()
            ));
        }
    }

    if !pending.is_empty() {
        s.push_str("\r\n[待恢复任务列表]\r\n");
        for r in pending {
            s.push_str(&format!(
                " - [{}] 会话 {} | {} | 预计：{} | 重试：{}/{}\r\n",
                r.client.display_zh(),
                &r.session_id[..r.session_id.len().min(12)],
                r.status.label_zh(),
                format_local_time(r.next_attempt_at),
                r.retry_count,
                r.max_retries
            ));
        }
    }
    s
}

/// 格式化系统托盘悬停提示文本（120 字符安全上限）。
pub fn format_tooltip(snap: &StatusSnapshot) -> String {
    let base = match snap.tray_color {
        TrayColor::Green => format!(
            "Agent Awake：阻止睡眠（{} 个任务）",
            snap.total_active_tasks
        ),
        TrayColor::Gray => "Agent Awake：全部空闲（允许睡眠）".to_string(),
        TrayColor::Yellow => "Agent Awake：额度暂停，等待恢复".to_string(),
        TrayColor::Red => "Agent Awake：检测或恢复异常".to_string(),
    };
    base.chars().take(120).collect()
}

/// 计算用于“增量按需重绘”的快照指纹，避免空闲时无效重绘。
pub fn render_fingerprint(snap: &StatusSnapshot) -> String {
    let pending = active_pending_resumes(snap);
    let task_titles: String = snap
        .tasks
        .iter()
        .map(|t| {
            format!(
                "{}:{}:{}",
                t.agent.display_zh(),
                t.title,
                t.state.label_zh()
            )
        })
        .collect::<Vec<_>>()
        .join("|");
    let pending_sig: String = pending
        .iter()
        .map(|r| {
            format!(
                "{}:{}:{}:{}",
                r.id,
                r.status.label_zh(),
                r.retry_count,
                r.next_attempt_at as i64
            )
        })
        .collect::<Vec<_>>()
        .join("|");
    format!(
        "{:?}|{}|{}|{}|{:?}|{}|{}|{}|{}|{}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{}|{}|{}",
        snap.tray_color,
        snap.preventing_sleep,
        snap.prevent_reason,
        snap.power_paused,
        snap.manual_hold_until.map(|v| v as i64),
        snap.total_active_tasks,
        snap.codex.state_label,
        snap.codex.active_task_count,
        snap.codex.hooks_installed,
        snap.antigravity.state_label,
        snap.antigravity.active_task_count,
        snap.antigravity.hooks_installed,
        snap.auto_resume_enabled,
        snap.quota_wait_mode,
        snap.next_resume_at.map(|v| v as i64),
        snap.last_error,
        snap.last_wake_source,
        snap.detection_sources.join(","),
        task_titles,
        pending_sig
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AgentSummary, VERSION};

    fn sample_snapshot() -> StatusSnapshot {
        StatusSnapshot {
            version: VERSION.to_string(),
            updated_at: 1_795_850_000.0,
            preventing_sleep: false,
            prevent_reason: "所有任务空闲，已恢复 Windows 原有睡眠策略".to_string(),
            power_paused: false,
            manual_hold_until: None,
            tray_color: TrayColor::Gray,
            total_active_tasks: 0,
            codex: AgentSummary {
                running: false,
                active_task_count: 0,
                state_label: "空闲".to_string(),
                sources: vec![],
                hooks_installed: true,
            },
            antigravity: AgentSummary {
                running: false,
                active_task_count: 0,
                state_label: "空闲".to_string(),
                sources: vec![],
                hooks_installed: true,
            },
            detection_sources: vec![],
            tasks: vec![],
            auto_resume_enabled: true,
            quota_wait_mode: QuotaWaitMode::EnergySaving,
            pending_resumes: vec![],
            next_resume_at: None,
            last_error: None,
            last_wake_source: None,
        }
    }

    #[test]
    fn tracker_records_state_transitions_without_duplicates() {
        let mut tracker = UiEventTracker::new(6);
        let mut snap = sample_snapshot();
        assert!(tracker.observe(&snap));
        assert_eq!(tracker.items().len(), 1);

        // 相同状态不重复追加
        assert!(!tracker.observe(&snap));
        assert_eq!(tracker.items().len(), 1);

        // 模拟 Codex 进入运行态并阻止睡眠
        snap.preventing_sleep = true;
        snap.tray_color = TrayColor::Green;
        snap.total_active_tasks = 1;
        snap.prevent_reason = "Agent Awake: Codex(1) 任务执行中".to_string();
        snap.codex.running = true;
        snap.codex.active_task_count = 1;
        snap.codex.state_label = "推理/等待模型响应".to_string();
        assert!(tracker.observe(&snap));
        assert!(tracker.items().len() >= 3);
    }

    #[test]
    fn fingerprint_stays_stable_when_only_timestamp_ticks() {
        let mut s1 = sample_snapshot();
        let mut s2 = sample_snapshot();
        s1.updated_at = 100.0;
        s2.updated_at = 101.0;
        assert_eq!(render_fingerprint(&s1), render_fingerprint(&s2));
    }
}
