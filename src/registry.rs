//! 统一 Task Registry 与防误判状态机。
//! Codex 与 Antigravity 分别维护独立任务集合，最终汇总至唯一的 Windows Power Manager。

use crate::config::{log_error, log_info, log_warn, AppConfig};
use crate::models::*;
use crate::power::PowerAsserting;
use crate::system;
use std::collections::{BTreeMap, BTreeSet};

type ClockFn = Box<dyn Fn() -> f64 + Send>;
type IdentityFn = Box<dyn Fn(i32) -> Option<String> + Send>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TaskKey {
    agent: u8,
    session_id: String,
}

impl TaskKey {
    fn new(agent: AgentKind, session_id: &str) -> Self {
        let code = match agent {
            AgentKind::Codex => 0,
            AgentKind::Antigravity => 1,
            AgentKind::Manual => 2,
        };
        Self {
            agent: code,
            session_id: session_id.to_string(),
        }
    }
}

/// 当任务进入额度耗尽状态时通知续跑引擎的事件载荷。
#[derive(Clone, Debug)]
pub struct QuotaInterruptionEvent {
    pub client: ResumeClientKind,
    pub execution_mode: CodexExecutionMode,
    pub session_id: String,
    pub task_id: String,
    pub cwd: String,
    pub interrupted_at: f64,
    pub reason: String,
    pub quota_reset_at: Option<f64>,
    pub reset_time_source: ResetTimeSource,
    pub quota_window_kind: QuotaWindowKind,
    pub minimal_context: String,
    pub model: Option<String>,
}

/// 统一任务注册表与防睡眠决策中心（唯一权威 `EffectivePowerState` 计算源）。
pub struct TaskRegistry {
    tasks: BTreeMap<TaskKey, TaskRecord>,
    power: Box<dyn PowerAsserting>,
    clock: ClockFn,
    process_identity: IdentityFn,
    pub config: AppConfig,
    /// 用户主动暂停防睡眠。
    pub power_paused: bool,
    /// 临时保持唤醒开始时间（Unix 秒）。
    pub temp_hold_started_at: Option<f64>,
    /// 临时保持唤醒绝对截止时间（epoch seconds）；Some(f64::INFINITY) 表示持续保持直到取消。
    pub manual_hold_until: Option<f64>,
    /// 唯一权威系统电源生效状态。
    pub effective_power_state: EffectivePowerState,
    /// 最近一次 Windows 电源 API 调用错误（含 Win32 错误码）。
    pub power_request_error: Option<String>,
    /// 标记配置发生自动变更（如临时保持到期恢复原策略），供守护进程持久化。
    pub config_dirty: bool,
    pub last_error: Option<String>,
    pub codex_hooks_installed: bool,
    pub antigravity_hooks_installed: bool,
    pub last_wake_source: Option<String>,
    /// 单调事件序号，用于去重与防乱序。
    event_seq: u64,
    /// 最近由本注册表识别出的额度耗尽事件队列，供上层自动续跑引擎消费。
    quota_events: Vec<QuotaInterruptionEvent>,
    /// 记录“已被明确取消或正常结束的会话最近结束时间”，防止乱序旧事件复活已结束任务。
    ended_sessions: BTreeMap<TaskKey, f64>,
}

impl TaskRegistry {
    pub fn new(power: Box<dyn PowerAsserting>, config: AppConfig) -> Self {
        Self::with_providers(
            power,
            config,
            Box::new(now),
            Box::new(system::process_identity),
        )
    }

    pub fn with_providers(
        power: Box<dyn PowerAsserting>,
        config: AppConfig,
        clock: ClockFn,
        process_identity: IdentityFn,
    ) -> Self {
        let mut reg = Self {
            tasks: BTreeMap::new(),
            power,
            clock,
            process_identity,
            config,
            power_paused: false,
            temp_hold_started_at: None,
            manual_hold_until: None,
            effective_power_state: EffectivePowerState::AutoIdle,
            power_request_error: None,
            config_dirty: false,
            last_error: None,
            codex_hooks_installed: false,
            antigravity_hooks_installed: false,
            last_wake_source: None,
            event_seq: 0,
            quota_events: Vec::new(),
            ended_sessions: BTreeMap::new(),
        };
        reg.restore_persisted_temp_hold();
        reg.reconcile_power(&[]);
        reg
    }

    /// 启动时从 `config.json` 恢复持久化的临时保持唤醒状态（严格按绝对到期时间，绝不重置时长）。
    fn restore_persisted_temp_hold(&mut self) {
        let now_ts = self.current_time();
        if let Some(until) = self.config.temp_hold_until {
            if !until.is_finite() || now_ts < until {
                self.temp_hold_started_at = self.config.temp_hold_started_at.or(Some(now_ts));
                self.manual_hold_until = Some(until);
                let rem_mins = ((until - now_ts).max(0.0) / 60.0).ceil() as u64;
                log_info(
                    "registry",
                    &format!(
                        "重启恢复临时保持唤醒：剩余约 {rem_mins} 分钟（预计到期 {}）",
                        format_local_time(until)
                    ),
                );
            } else {
                // 启动时发现已到期：立即恢复之前的睡眠策略，绝不重新获得完整时长
                if let Some(prev) = self.config.temp_hold_prev_mode.take() {
                    self.config.quota_wait_mode = prev;
                }
                self.config.temp_hold_started_at = None;
                self.config.temp_hold_until = None;
                self.temp_hold_started_at = None;
                self.manual_hold_until = None;
                self.config_dirty = true;
                log_info(
                    "registry",
                    &format!(
                        "重启检测到持久化临时保持唤醒已到期，已立即恢复原睡眠策略：{}",
                        self.config.quota_wait_mode.label_zh()
                    ),
                );
            }
        }
    }

    pub fn take_config_dirty(&mut self) -> bool {
        let dirty = self.config_dirty;
        self.config_dirty = false;
        dirty
    }

    pub fn current_time(&self) -> f64 {
        (self.clock)()
    }

    pub fn drain_quota_events(&mut self) -> Vec<QuotaInterruptionEvent> {
        std::mem::take(&mut self.quota_events)
    }

    pub fn is_preventing_sleep(&self) -> bool {
        self.power.is_active()
    }

    pub fn is_display_wake_active(&self) -> bool {
        self.power.is_display_active()
    }

    /// UIA 唤醒桌面期间的临时亮屏请求（与系统防睡眠完全独立，释放时绝不影响系统防睡眠）。
    pub fn set_uia_display_wake(&mut self, active: bool, reason: &str) -> Result<(), String> {
        if active {
            self.power.activate_display_temp(reason)
        } else {
            self.power.deactivate_display_temp();
            Ok(())
        }
    }

    pub fn set_power_paused(&mut self, paused: bool) {
        self.set_power_paused_with_pending(paused, &[]);
    }

    pub fn set_power_paused_with_pending(
        &mut self,
        paused: bool,
        pending_resumes: &[PendingResume],
    ) {
        self.power_paused = paused;
        log_info(
            "registry",
            if paused {
                "用户暂停防睡眠保护"
            } else {
                "用户恢复防睡眠保护"
            },
        );
        self.reconcile_power(pending_resumes);
    }

    /// 原子切换睡眠策略：先调用 Windows 电源 API 并校验返回值，失败则回滚到原有有效策略，绝不伪报成功。
    pub fn set_sleep_policy(
        &mut self,
        mode: QuotaWaitMode,
        pending_resumes: &[PendingResume],
    ) -> Result<(), String> {
        let prev_mode = self.config.quota_wait_mode;
        self.config.quota_wait_mode = mode;

        // 若当前不在暂停态且需要保持系统唤醒，立即同步调用 Windows 电源 API 并检查返回值
        if !self.power_paused {
            let (desired_state, should_hold, reason) =
                self.compute_effective_power_state(pending_resumes);
            if should_hold {
                if let Err(err) = self.power.activate(&reason) {
                    // 严格回滚到切换前的有效策略，绝不假装成功
                    self.config.quota_wait_mode = prev_mode;
                    self.effective_power_state = EffectivePowerState::PowerRequestFailed;
                    self.power_request_error = Some(err.clone());
                    self.last_error = Some(err.clone());
                    log_error(
                        "power",
                        &format!(
                            "切换睡眠策略为 {} 失败（已回滚保留原策略 {}）: {err}",
                            mode.label_zh(),
                            prev_mode.label_zh()
                        ),
                    );
                    return Err(err);
                }
                self.power_request_error = None;
                self.clear_power_last_error();
                self.effective_power_state = desired_state;
            } else {
                self.power.deactivate();
                self.power_request_error = None;
                self.clear_power_last_error();
                self.effective_power_state = desired_state;
            }
        } else {
            self.reconcile_power(pending_resumes);
        }

        // 若用户在临时保持唤醒期间主动手动切换了底层睡眠策略，也同步更新到期后恢复目标
        if self.manual_hold_until.is_some() {
            self.config.temp_hold_prev_mode = Some(mode);
        }
        self.config_dirty = true;
        log_info(
            "power",
            &format!(
                "已切换睡眠策略为 {}（当前生效状态：{} [{}]，系统防睡眠={}）",
                mode.label_zh(),
                self.effective_power_state.label_zh(),
                self.effective_power_state.code_str(),
                self.power.is_active()
            ),
        );
        Ok(())
    }

    /// 设置自定义小时数（1–24 整数）的临时保持唤醒，并持久化绝对到期时间。
    pub fn set_temp_hold_hours(
        &mut self,
        hours: u32,
        pending_resumes: &[PendingResume],
    ) -> Result<f64, String> {
        if !(1..=24).contains(&hours) {
            return Err("临时保持小时数必须是 1 到 24 之间的整数".to_string());
        }
        let secs = f64::from(hours) * 3600.0;
        self.set_manual_hold_with_pending(Some(secs), pending_resumes)?;
        Ok(self
            .manual_hold_until
            .unwrap_or_else(|| self.current_time() + secs))
    }

    pub fn set_manual_hold(&mut self, seconds: Option<f64>) {
        let _ = self.set_manual_hold_with_pending(seconds, &[]);
    }

    pub fn set_manual_hold_with_pending(
        &mut self,
        seconds: Option<f64>,
        pending_resumes: &[PendingResume],
    ) -> Result<(), String> {
        let now_ts = self.current_time();
        let prev_started = self.temp_hold_started_at;
        let prev_until = self.manual_hold_until;
        let prev_saved_mode = self.config.temp_hold_prev_mode;

        if let Some(s) = seconds {
            let until = if s <= 0.0 { f64::INFINITY } else { now_ts + s };
            if self.config.temp_hold_prev_mode.is_none() {
                self.config.temp_hold_prev_mode = Some(self.config.quota_wait_mode);
            }
            self.temp_hold_started_at = Some(now_ts);
            self.manual_hold_until = Some(until);
            self.config.temp_hold_started_at = Some(now_ts);
            self.config.temp_hold_until = until.is_finite().then_some(until);

            if !self.power_paused {
                let (desired_state, _, reason) =
                    self.compute_effective_power_state(pending_resumes);
                if let Err(err) = self.power.activate(&reason) {
                    // 回滚临时保持状态
                    self.temp_hold_started_at = prev_started;
                    self.manual_hold_until = prev_until;
                    self.config.temp_hold_started_at = prev_started;
                    self.config.temp_hold_until = prev_until.filter(|v| v.is_finite());
                    self.config.temp_hold_prev_mode = prev_saved_mode;
                    self.effective_power_state = EffectivePowerState::PowerRequestFailed;
                    self.power_request_error = Some(err.clone());
                    self.last_error = Some(err.clone());
                    log_error("power", &format!("开启临时保持唤醒失败: {err}"));
                    return Err(err);
                }
                self.power_request_error = None;
                self.clear_power_last_error();
                self.effective_power_state = desired_state;
            }
            self.config_dirty = true;
            log_info(
                "registry",
                &format!(
                    "已开启临时保持唤醒（时长 {} 秒，预计结束 {}）",
                    s as u64,
                    if until.is_finite() {
                        format_local_time(until)
                    } else {
                        "手动取消前".to_string()
                    }
                ),
            );
            Ok(())
        } else {
            self.clear_manual_hold_with_pending(pending_resumes);
            Ok(())
        }
    }

    pub fn clear_manual_hold(&mut self) {
        self.clear_manual_hold_with_pending(&[]);
    }

    pub fn clear_manual_hold_with_pending(&mut self, pending_resumes: &[PendingResume]) {
        let was_active = self.manual_hold_until.is_some() || self.config.temp_hold_until.is_some();
        self.temp_hold_started_at = None;
        self.manual_hold_until = None;
        self.config.temp_hold_started_at = None;
        self.config.temp_hold_until = None;
        if let Some(prev) = self.config.temp_hold_prev_mode.take() {
            self.config.quota_wait_mode = prev;
        }
        if was_active {
            self.config_dirty = true;
            log_info(
                "registry",
                &format!(
                    "已取消临时保持唤醒，恢复原睡眠策略：{}",
                    self.config.quota_wait_mode.label_zh()
                ),
            );
        }
        self.reconcile_power(pending_resumes);
    }

    fn clear_power_last_error(&mut self) {
        if self
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("Power") || e.contains("电源请求"))
        {
            self.last_error = None;
        }
    }

    /// 处理来自 Hooks / Rollout 日志 / Antigravity 状态接口 / MCP 的统一事件。
    pub fn ingest_event(
        &mut self,
        ev: AgentEventPayload,
        pending_resumes: &[PendingResume],
    ) -> String {
        let now_ts = self.current_time();
        let ev_time = ev.event_time.unwrap_or(now_ts);
        let key = TaskKey::new(ev.agent, &ev.session_id);
        let event_name = ev.event_name.as_str();

        // 防乱序：若收到的结束/取消事件时间戳早于当前任务的最近活跃事件，忽略旧事件。
        if matches!(
            event_name,
            "Stop" | "SessionEnd" | "task_complete" | "turn_aborted" | "idle" | "release"
        ) {
            if let Some(existing) = self.tasks.get(&key) {
                if ev_time + 1.0 < existing.last_event_at && existing.source <= ev.source {
                    return existing.id.clone();
                }
            }
        }

        // 若某会话已明确结束且收到更早时间戳的迟到启动/工具事件，忽略以防僵尸复活。
        if matches!(
            event_name,
            "PreToolUse" | "PostToolUse" | "PostInvocation" | "heartbeat"
        ) {
            if let Some(&ended_at) = self.ended_sessions.get(&key) {
                if ev_time + 0.5 < ended_at {
                    return String::new();
                }
            }
        }

        self.event_seq += 1;
        let seq = self.event_seq;

        // 判断是否属于额度耗尽事件
        let is_quota_exhausted = matches!(ev.state, Some(TaskState::QuotaExhausted))
            || event_name == "quota_exhausted"
            || (matches!(event_name, "Stop" | "task_complete")
                && ev
                    .error_message
                    .as_deref()
                    .is_some_and(is_quota_error_message));

        if is_quota_exhausted {
            let task_id = self
                .tasks
                .get(&key)
                .map(|t| t.id.clone())
                .unwrap_or_else(new_id);
            let cwd = ev
                .cwd
                .clone()
                .or_else(|| self.tasks.get(&key).and_then(|t| t.cwd.clone()))
                .unwrap_or_default();
            let title = ev
                .title
                .clone()
                .or_else(|| self.tasks.get(&key).map(|t| t.title.clone()))
                .unwrap_or_else(|| {
                    format!(
                        "{} 会话 {}",
                        ev.agent.display_zh(),
                        short_id(&ev.session_id)
                    )
                });
            let client = ev.client_kind.unwrap_or(match ev.agent {
                AgentKind::Codex => ResumeClientKind::Codex,
                AgentKind::Antigravity => ResumeClientKind::AntigravityDesktop,
                AgentKind::Manual => ResumeClientKind::Codex,
            });
            let reason = ev
                .error_message
                .clone()
                .or(ev.detail.clone())
                .unwrap_or_else(|| "模型额度耗尽".to_string());
            let reset_source = ev
                .reset_time_source
                .unwrap_or(if ev.quota_reset_at.is_some() {
                    ResetTimeSource::RateLimitTimestamp
                } else {
                    ResetTimeSource::ConfiguredFallback
                });

            let exec_mode = ev
                .execution_mode
                .or_else(|| self.tasks.get(&key).and_then(|t| t.execution_mode))
                .unwrap_or_default();

            self.tasks.remove(&key);
            self.ended_sessions.insert(key, ev_time);
            self.quota_events.push(QuotaInterruptionEvent {
                client,
                execution_mode: exec_mode,
                session_id: ev.session_id.clone(),
                task_id: task_id.clone(),
                cwd,
                interrupted_at: ev_time,
                reason: reason.clone(),
                quota_reset_at: ev.quota_reset_at,
                reset_time_source: reset_source,
                quota_window_kind: ev.quota_window_kind.unwrap_or_default(),
                minimal_context: title,
                model: ev.model.clone(),
            });
            log_warn(
                "registry",
                &format!(
                    "识别到 {} 额度耗尽 (session={}): {}",
                    ev.agent.display_zh(),
                    short_id(&ev.session_id),
                    reason
                ),
            );
            self.reconcile_power(pending_resumes);
            return task_id;
        }

        // 处理取消 / 异常终止 / 释放事件
        if matches!(ev.state, Some(TaskState::Canceled | TaskState::Failed))
            || matches!(event_name, "turn_aborted" | "user_canceled" | "cancel")
        {
            let id = self.tasks.remove(&key).map(|t| t.id).unwrap_or_default();
            self.ended_sessions.insert(key, ev_time);
            log_info(
                "registry",
                &format!(
                    "{} 任务取消/异常结束 (session={}, event={})",
                    ev.agent.display_zh(),
                    short_id(&ev.session_id),
                    event_name
                ),
            );
            self.reconcile_power(pending_resumes);
            return id;
        }

        // 处理正常结束事件（进入 30s 延迟复核，或发现仍有后台子任务时转入 BackgroundSubtask）
        if matches!(
            event_name,
            "Stop" | "SessionEnd" | "task_complete" | "idle" | "release"
        ) || matches!(ev.state, Some(TaskState::Completed))
        {
            // 若 Antigravity Stop 明确报告 fullyIdle == false，说明仍有后台子任务，继续保持唤醒！
            if ev.fully_idle == Some(false) {
                let id = self.upsert_active(
                    key,
                    &ev,
                    TaskState::BackgroundSubtask,
                    now_ts,
                    seq,
                    pending_resumes,
                );
                return id;
            }

            if let Some(bg_list) = self.tasks.get(&key).map(|t| t.background_pids.clone()) {
                // 检查是否仍有显式追踪的后台子进程存活
                let alive_bg = self.filter_alive_bg(&bg_list);
                let task = self.tasks.get_mut(&key).unwrap();
                if !alive_bg.is_empty() {
                    task.background_pids = alive_bg;
                    task.state = TaskState::BackgroundSubtask;
                    task.last_event_at = now_ts;
                    task.last_event_seq = seq;
                    task.grace_until = None;
                    let id = task.id.clone();
                    self.reconcile_power(pending_resumes);
                    return id;
                }

                // 显式 MCP release 或 SessionEnd 且无后台子任务 -> 进入较短复核或直接结束
                if event_name == "release" {
                    let id = task.id.clone();
                    self.tasks.remove(&key);
                    self.ended_sessions.insert(key, ev_time);
                    self.reconcile_power(pending_resumes);
                    return id;
                }

                // 可靠任务结束事件 -> 默认 30s 延迟复核窗口；启发式结束 -> 较长观察窗口
                let grace = if ev.source.is_reliable() {
                    self.config.finish_grace_secs as f64
                } else {
                    self.config.heuristic_idle_grace_secs as f64
                };
                if task.state != TaskState::FinishingGrace {
                    task.state = TaskState::FinishingGrace;
                    task.grace_until = Some(now_ts + grace);
                    task.last_event_at = now_ts;
                    task.last_event_seq = seq;
                    task.detail =
                        Some(format!("收到 {}，复核等待 {} 秒", event_name, grace as u64));
                    log_info(
                        "registry",
                        &format!(
                            "任务进入结束复核({}s): {} (event={})",
                            grace as u64, task.title, event_name
                        ),
                    );
                }
                let id = task.id.clone();
                self.reconcile_power(pending_resumes);
                return id;
            }
            return String::new();
        }

        // 其余事件均属于活跃运行状态（推理、工具调用、SSH、等待审批、重连等）
        let desired_state = ev.state.unwrap_or_else(|| match event_name {
            "PermissionRequest" | "waiting_approval" => TaskState::WaitingUserApproval,
            "PreToolUse" | "PostToolUse" => {
                if ev
                    .detail
                    .as_deref()
                    .is_some_and(system::is_ssh_command_text)
                {
                    TaskState::RunningRemoteSsh
                } else {
                    TaskState::RunningTool
                }
            }
            "network_reconnecting" => TaskState::NetworkReconnecting,
            "background_subtask" => TaskState::BackgroundSubtask,
            _ => TaskState::RunningReasoning,
        });

        self.ended_sessions.remove(&key);
        self.upsert_active(key, &ev, desired_state, now_ts, seq, pending_resumes)
    }

    fn upsert_active(
        &mut self,
        key: TaskKey,
        ev: &AgentEventPayload,
        state: TaskState,
        now_ts: f64,
        seq: u64,
        pending_resumes: &[PendingResume],
    ) -> String {
        let proc_identity = ev.process_id.and_then(|pid| (self.process_identity)(pid));
        let mut bg_pairs: Vec<(i32, String)> = ev
            .background_pids
            .iter()
            .filter_map(|&pid| (self.process_identity)(pid).map(|id| (pid, id)))
            .collect();

        let id = if let Some(existing) = self.tasks.get_mut(&key) {
            // 更高优先级可靠信号覆盖启发式来源
            if ev.source < existing.source {
                existing.source = ev.source;
            }
            existing.state = state;
            existing.last_event_at = now_ts;
            existing.last_event_seq = seq;
            existing.grace_until = None;
            if state == TaskState::WaitingUserApproval {
                existing.approval_since.get_or_insert(now_ts);
            } else {
                existing.approval_since = None;
            }
            if let Some(title) = &ev.title {
                if !title.trim().is_empty() {
                    existing.title = title.clone();
                }
            }
            if let Some(cwd) = &ev.cwd {
                if !cwd.trim().is_empty() {
                    existing.cwd = Some(cwd.clone());
                }
            }
            if let Some(detail) = &ev.detail {
                existing.detail = Some(detail.clone());
            }
            if let (Some(pid), Some(ident)) = (ev.process_id, proc_identity) {
                existing.process_id = Some(pid);
                existing.process_identity = Some(ident);
            }
            for pair in bg_pairs.drain(..) {
                if !existing.background_pids.contains(&pair) {
                    existing.background_pids.push(pair);
                }
            }
            if ev.execution_mode.is_some() {
                existing.execution_mode = ev.execution_mode;
            }
            existing.id.clone()
        } else {
            let id = new_id();
            let title = ev.title.clone().unwrap_or_else(|| {
                let folder = ev
                    .cwd
                    .as_deref()
                    .and_then(|p| p.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next())
                    .unwrap_or("");
                if folder.is_empty() {
                    format!("{} 任务", ev.agent.display_zh())
                } else {
                    format!("{} · {}", ev.agent.display_zh(), folder)
                }
            });
            let record = TaskRecord {
                id: id.clone(),
                agent: ev.agent,
                session_id: ev.session_id.clone(),
                title,
                cwd: ev.cwd.clone(),
                state,
                source: ev.source,
                started_at: now_ts,
                last_event_at: now_ts,
                last_event_seq: seq,
                grace_until: None,
                approval_since: (state == TaskState::WaitingUserApproval).then_some(now_ts),
                process_id: proc_identity.as_ref().and(ev.process_id),
                process_identity: proc_identity,
                background_pids: bg_pairs,
                expires_at: None,
                detail: ev.detail.clone(),
                execution_mode: ev.execution_mode.or_else(|| {
                    (ev.agent == AgentKind::Codex).then_some(CodexExecutionMode::DesktopUia)
                }),
            };
            log_info(
                "registry",
                &format!(
                    "任务启动: {} [{}] ({})",
                    record.title,
                    record.state.label_zh(),
                    record.source.label_zh()
                ),
            );
            self.tasks.insert(key, record);
            id
        };

        self.reconcile_power(pending_resumes);
        id
    }

    /// MCP 租约申请。
    pub fn mcp_acquire(
        &mut self,
        title: &str,
        ttl_secs: f64,
        pid: Option<i32>,
        pending_resumes: &[PendingResume],
    ) -> AppResult<String> {
        let now_ts = self.current_time();
        let ttl = ttl_secs.clamp(10.0, 86400.0);
        let id = new_id();
        let key = TaskKey::new(AgentKind::Antigravity, &format!("mcp-{id}"));
        let ident = pid.and_then(|p| (self.process_identity)(p));
        if pid.is_some() && ident.is_none() {
            return Err(AppError::msg("指定 PID 进程不存在"));
        }
        let rec = TaskRecord {
            id: id.clone(),
            agent: AgentKind::Antigravity,
            session_id: format!("mcp-{id}"),
            title: title.trim().to_string(),
            cwd: None,
            state: TaskState::RunningTool,
            source: DetectionSource::McpLease,
            started_at: now_ts,
            last_event_at: now_ts,
            last_event_seq: {
                self.event_seq += 1;
                self.event_seq
            },
            grace_until: None,
            approval_since: None,
            process_id: pid,
            process_identity: ident,
            background_pids: Vec::new(),
            expires_at: Some(now_ts + ttl),
            detail: Some("MCP 租约保活".to_string()),
            execution_mode: None,
        };
        self.tasks.insert(key, rec);
        self.reconcile_power(pending_resumes);
        Ok(id)
    }

    /// MCP 心跳续期。
    pub fn mcp_heartbeat(
        &mut self,
        task_id: &str,
        ttl_secs: f64,
        detail: Option<String>,
        pending_resumes: &[PendingResume],
    ) -> AppResult<()> {
        let now_ts = self.current_time();
        let ttl = ttl_secs.clamp(10.0, 86400.0);
        let Some(rec) = self.tasks.values_mut().find(|t| t.id == task_id) else {
            return Err(AppError::msg("未找到对应的 MCP 租约"));
        };
        rec.last_event_at = now_ts;
        rec.expires_at = Some(now_ts + ttl);
        rec.grace_until = None;
        if let Some(d) = detail {
            rec.detail = Some(d);
        }
        self.reconcile_power(pending_resumes);
        Ok(())
    }

    /// MCP 主动释放租约。
    pub fn mcp_release(&mut self, task_id: &str, pending_resumes: &[PendingResume]) {
        self.tasks.retain(|_, v| v.id != task_id);
        self.reconcile_power(pending_resumes);
    }

    /// 同步 Antigravity 官方本地状态快照（`conversation_summaries.db`）：
    /// - 正在运行的会话立即登记/刷新心跳（但若刚收到 Stop Hook 不足 6 秒，避免被延迟刷盘的 DB 抢回运行态）；
    /// - 权威 DB 已显示空闲且超过 6 秒防抖窗口的 Antigravity 会话（含 Hooks 登记的会话，不含显式 MCP 租约）
    ///   均统一转入 30 秒结束复核，彻底杜绝 Hook 缺失或状态错位导致空闲时永远阻止睡眠！
    #[allow(clippy::type_complexity)]
    pub fn sync_antigravity_official_active(
        &mut self,
        active_sessions: &[(String, String, Option<String>, TaskState, Option<i32>)],
        pending_resumes: &[PendingResume],
    ) {
        let now_ts = self.current_time();
        let mut active_ids = BTreeSet::new();
        for (sid, title, cwd, state, pid) in active_sessions {
            active_ids.insert(sid.clone());
            let key = TaskKey::new(AgentKind::Antigravity, sid);
            // 若该会话刚刚通过可靠 Stop Hook 进入 FinishingGrace（6 秒内），不让延迟刷盘的 DB 瞬间覆盖回运行态
            if let Some(existing) = self.tasks.get(&key) {
                if existing.state == TaskState::FinishingGrace
                    && now_ts - existing.last_event_at < 6.0
                {
                    continue;
                }
            }
            let ev = AgentEventPayload {
                agent: AgentKind::Antigravity,
                session_id: sid.clone(),
                event_name: "official_state_running".to_string(),
                state: Some(*state),
                source: DetectionSource::OfficialLocalApi,
                title: Some(title.clone()),
                cwd: cwd.clone(),
                detail: Some(state.label_zh().to_string()),
                process_id: *pid,
                background_pids: Vec::new(),
                event_time: Some(now_ts),
                quota_reset_at: None,
                reset_time_source: None,
                quota_window_kind: None,
                error_message: None,
                fully_idle: Some(false),
                model: None,
                client_kind: Some(ResumeClientKind::AntigravityDesktop),
                execution_mode: None,
            };
            self.ingest_event(ev, pending_resumes);
        }

        // 权威 DB 确认已不再处于运行/后台子任务态的 Antigravity 会话（无论由 Hook 还是 DB 登记，排除显式 MCP 租约）：
        // 超过 6 秒防抖窗口（避开 PreInvocation 刚触发、DB 尚未写入的瞬间）后统一转入 FinishingGrace。
        let gone_keys: Vec<TaskKey> = self
            .tasks
            .iter()
            .filter(|(k, t)| {
                k.agent == 1
                    && t.source != DetectionSource::McpLease
                    && t.state != TaskState::FinishingGrace
                    && t.state != TaskState::WaitingUserApproval
                    && !active_ids.contains(&t.session_id)
                    && (t.source == DetectionSource::OfficialLocalApi
                        || now_ts - t.last_event_at >= 6.0)
            })
            .map(|(k, _)| k.clone())
            .collect();

        for key in gone_keys {
            if let Some(task) = self.tasks.get_mut(&key) {
                task.state = TaskState::FinishingGrace;
                task.grace_until = Some(now_ts + self.config.finish_grace_secs as f64);
                task.last_event_at = now_ts;
                task.detail = Some("Antigravity 官方状态库已转为空闲，复核等待中".to_string());
                log_info(
                    "registry",
                    &format!(
                        "Antigravity 官方状态库确认空闲，进入结束复核({}s): {}",
                        self.config.finish_grace_secs, task.title
                    ),
                );
            }
        }
        self.reconcile_power(pending_resumes);
    }

    fn filter_alive_bg(&self, bg: &[(i32, String)]) -> Vec<(i32, String)> {
        bg.iter()
            .filter(|(pid, ident)| (self.process_identity)(*pid).as_deref() == Some(ident.as_str()))
            .cloned()
            .collect()
    }

    /// 每秒定时巡检：执行结束复核到期清理、PID 异常退出清理、审批超时、MCP 过期及信号丢失限时保护。
    pub fn tick(&mut self, pending_resumes: &[PendingResume]) {
        let now_ts = self.current_time();

        // 清理已过期的临时手动保持唤醒，并自动恢复之前的睡眠策略（与任务防睡眠完全独立）
        if let Some(until) = self.manual_hold_until {
            if until.is_finite() && now_ts >= until {
                self.temp_hold_started_at = None;
                self.manual_hold_until = None;
                self.config.temp_hold_started_at = None;
                self.config.temp_hold_until = None;
                if let Some(prev) = self.config.temp_hold_prev_mode.take() {
                    self.config.quota_wait_mode = prev;
                }
                self.config_dirty = true;
                log_info(
                    "registry",
                    &format!(
                        "临时保持唤醒已到期自动释放，已恢复原睡眠策略：{}",
                        self.config.quota_wait_mode.label_zh()
                    ),
                );
            }
        }

        // 定期清理历史结束记录（仅保留最近 10 分钟用于乱序防护）
        self.ended_sessions
            .retain(|_, ended_at| now_ts - *ended_at < 600.0);

        let mut to_remove = Vec::new();
        let approval_timeout = self.config.approval_wait_timeout_secs as f64;
        let signal_loss_hold = self.config.signal_loss_hold_secs as f64;

        let keys: Vec<TaskKey> = self.tasks.keys().cloned().collect();
        for key in keys {
            let Some(task) = self.tasks.get(&key).cloned() else {
                continue;
            };

            // 1. 过滤已退出的后台子进程
            let alive_bg = self.filter_alive_bg(&task.background_pids);

            // 2. 检查显式租约到期（仅针对 MCP 租约）
            if let Some(exp) = task.expires_at {
                if now_ts >= exp && alive_bg.is_empty() {
                    log_info("registry", &format!("租约到期清理: {}", task.title));
                    to_remove.push(key);
                    continue;
                }
            }

            // 3. 检查 30s 结束复核窗口是否到期
            if task.state == TaskState::FinishingGrace {
                if let Some(until) = task.grace_until {
                    if now_ts >= until && alive_bg.is_empty() {
                        log_info(
                            "registry",
                            &format!("任务结束复核完成并释放: {}", task.title),
                        );
                        self.ended_sessions.insert(key.clone(), now_ts);
                        to_remove.push(key);
                        continue;
                    }
                }
            }

            // 4. 检查关联主进程是否异常退出（含 PID 复用防护！）
            if let (Some(pid), Some(expected_ident)) =
                (task.process_id, task.process_identity.as_deref())
            {
                let proc_alive = (self.process_identity)(pid).as_deref() == Some(expected_ident);
                if !proc_alive {
                    if !alive_bg.is_empty() {
                        // 主进程退出但仍有明确关联的后台子任务：保留至后台子任务退出
                        if let Some(t) = self.tasks.get_mut(&key) {
                            t.process_id = None;
                            t.process_identity = None;
                            t.background_pids = alive_bg.clone();
                            t.state = TaskState::BackgroundSubtask;
                            t.detail = Some("主进程退出，等待后台子任务结束".to_string());
                        }
                        continue;
                    } else {
                        log_warn(
                            "registry",
                            &format!(
                                "进程 (PID={pid}) 异常退出或已关闭，清理任务: {}",
                                task.title
                            ),
                        );
                        self.ended_sessions.insert(key.clone(), now_ts);
                        to_remove.push(key);
                        continue;
                    }
                }
            } else if task.state == TaskState::BackgroundSubtask
                && !task.background_pids.is_empty()
                && alive_bg.is_empty()
            {
                // 原本只剩后台子进程，现在全部退出 -> 进入结束复核
                if let Some(t) = self.tasks.get_mut(&key) {
                    t.background_pids.clear();
                    t.state = TaskState::FinishingGrace;
                    t.grace_until = Some(now_ts + self.config.finish_grace_secs as f64);
                    t.detail = Some("后台子任务已结束，复核中".to_string());
                }
                continue;
            }

            // 5. 等待用户确认超时检查（默认 30 分钟，防止卡在确认弹窗整夜不睡）
            if task.state == TaskState::WaitingUserApproval && approval_timeout > 0.0 {
                if let Some(since) = task.approval_since {
                    if now_ts - since >= approval_timeout {
                        log_warn(
                            "registry",
                            &format!(
                                "等待用户确认超过 {} 秒，释放防睡眠保护: {}",
                                self.config.approval_wait_timeout_secs, task.title
                            ),
                        );
                        to_remove.push(key);
                        continue;
                    }
                }
            }

            // 6. 信号丢失有限保守保护：
            //    仅当任务既没有绑定可验证的存活进程、又长期没有任何状态/日志/接口心跳时触发复核释放；
            //    若任务绑定了存活的客户端进程且处于 SSH/模型推理/工具运行中，绝不仅因运行时间长而判定僵尸！
            if task.process_id.is_none()
                && alive_bg.is_empty()
                && task.expires_at.is_none()
                && task.state != TaskState::FinishingGrace
                && task.state != TaskState::WaitingUserApproval
                && signal_loss_hold > 0.0
                && now_ts - task.last_event_at >= signal_loss_hold
            {
                log_warn(
                    "registry",
                    &format!(
                        "无绑定进程且超过 {} 秒无状态信号，保守保护期满释放: {}",
                        self.config.signal_loss_hold_secs, task.title
                    ),
                );
                to_remove.push(key);
                continue;
            }

            // 更新过滤后的后台子进程列表
            if let Some(t) = self.tasks.get_mut(&key) {
                t.background_pids = alive_bg;
            }
        }

        for key in to_remove {
            self.tasks.remove(&key);
        }

        self.reconcile_power(pending_resumes);
    }

    /// 唯一电源仲裁出口：汇总活跃任务、临时保持唤醒、UIA 续跑与手动保持唤醒策略。
    /// 只有当全部防睡眠来源都失效后，才撤销 `PowerRequestSystemRequired`。
    pub fn reconcile_power(&mut self, pending_resumes: &[PendingResume]) {
        if self.power_paused {
            self.power.deactivate();
            self.effective_power_state = EffectivePowerState::AutoIdle;
            self.power_request_error = None;
            return;
        }

        let (desired_state, should_hold, reason) =
            self.compute_effective_power_state(pending_resumes);
        if should_hold {
            if let Err(err) = self.power.activate(&reason) {
                self.effective_power_state = EffectivePowerState::PowerRequestFailed;
                self.power_request_error = Some(err.clone());
                self.last_error = Some(err.clone());
                log_error("power", &format!("申请防睡眠失败: {err}"));
            } else {
                self.effective_power_state = desired_state;
                self.power_request_error = None;
                self.clear_power_last_error();
            }
        } else {
            self.power.deactivate();
            self.effective_power_state = EffectivePowerState::AutoIdle;
            self.power_request_error = None;
            self.clear_power_last_error();
        }
    }

    /// 计算唯一权威 `EffectivePowerState`（任务、临时保持、UIA 续跑与手动保持相互独立，任一有效即禁止系统睡眠）。
    fn compute_effective_power_state(
        &self,
        pending_resumes: &[PendingResume],
    ) -> (EffectivePowerState, bool, String) {
        let mut active_agents = Vec::new();
        let codex_count = self
            .tasks
            .values()
            .filter(|t| t.agent == AgentKind::Codex && t.state.keeps_awake())
            .count();
        let agy_count = self
            .tasks
            .values()
            .filter(|t| t.agent == AgentKind::Antigravity && t.state.keeps_awake())
            .count();

        if codex_count > 0 {
            active_agents.push(format!("Codex({codex_count})"));
        }
        if agy_count > 0 {
            active_agents.push(format!("Antigravity({agy_count})"));
        }

        // 来源 1：活跃 AI 任务
        if !active_agents.is_empty() {
            return (
                EffectivePowerState::TaskKeepAwake,
                true,
                format!("Agent Awake: {} 任务执行中", active_agents.join(" + ")),
            );
        }

        // 来源 2：用户临时保持唤醒（独立于任务，未到期前始终生效）
        if let Some(until) = self.manual_hold_until {
            if !until.is_finite() || self.current_time() < until {
                return (
                    EffectivePowerState::TemporaryKeepAwake,
                    true,
                    "Windows 系统睡眠已禁止，显示器允许正常关闭。".to_string(),
                );
            }
        }

        // 来源 3：正在执行 UIA 自动续跑流程（含唤醒稳定、亮屏检查、UIA 操作与生成确认）
        if pending_resumes
            .iter()
            .any(|r| r.can_auto_resume && r.status.is_active_execution())
        {
            return (
                EffectivePowerState::ResumeKeepAwake,
                true,
                "正在执行 Windows UIA 自动续跑，暂时保持系统唤醒。".to_string(),
            );
        }

        // 来源 4：用户主动设置保持唤醒策略（不休眠，允许息屏）—— 即使有效任务数为 0 也必须立即生效！
        if self.config.quota_wait_mode == QuotaWaitMode::ReliableResume {
            return (
                EffectivePowerState::ManualKeepAwake,
                true,
                "Windows 系统睡眠已禁止，显示器允许正常关闭。".to_string(),
            );
        }

        (
            EffectivePowerState::AutoIdle,
            false,
            "所有任务空闲，已恢复 Windows 原有睡眠策略".to_string(),
        )
    }

    /// 退出前强制释放所有电源请求（系统防睡眠 + 临时亮屏）。
    pub fn shutdown(&mut self) {
        self.tasks.clear();
        self.power.deactivate_display_temp();
        self.power.deactivate();
        self.effective_power_state = EffectivePowerState::AutoIdle;
    }

    /// 生成供托盘界面、CLI 与 MCP 使用的完整状态快照（全部状态唯一派生自 `EffectivePowerState`）。
    pub fn snapshot(&self, pending_resumes: &[PendingResume]) -> StatusSnapshot {
        let now_ts = self.current_time();
        let codex = self.summarize_agent(AgentKind::Codex, self.codex_hooks_installed);
        let antigravity =
            self.summarize_agent(AgentKind::Antigravity, self.antigravity_hooks_installed);
        let total_active_tasks = codex.active_task_count + antigravity.active_task_count;

        let (eff_state, reason) = if self.power_paused {
            (
                EffectivePowerState::AutoIdle,
                "用户已暂停防睡眠保护".to_string(),
            )
        } else if self.effective_power_state == EffectivePowerState::PowerRequestFailed {
            (
                EffectivePowerState::PowerRequestFailed,
                self.power_request_error
                    .clone()
                    .unwrap_or_else(|| "Windows 电源请求失败".to_string()),
            )
        } else {
            let (computed, should_hold, r) = self.compute_effective_power_state(pending_resumes);
            // 防状态分裂：若计算认为应保持唤醒但底层电源句柄未激活，以真实底层状态为准
            if should_hold && !self.power.is_active() {
                (
                    EffectivePowerState::PowerRequestFailed,
                    self.power_request_error
                        .clone()
                        .unwrap_or_else(|| "Windows 电源请求未生效".to_string()),
                )
            } else {
                (computed, r)
            }
        };

        let mut sources = BTreeSet::new();
        for t in self.tasks.values() {
            sources.insert(t.source.label_zh().to_string());
        }
        if self.manual_hold_until.is_some() {
            sources.insert(DetectionSource::ManualHold.label_zh().to_string());
        } else if eff_state == EffectivePowerState::ManualKeepAwake {
            sources.insert("手动保持唤醒策略".to_string());
        }

        let has_pending_resume = pending_resumes
            .iter()
            .any(|r| r.status.is_pending() || r.status.is_attention_state());
        let has_resume_failure = pending_resumes.iter().any(|r| {
            matches!(
                r.status,
                ResumeStatus::TargetNotFound
                    | ResumeStatus::TargetUnverified
                    | ResumeStatus::UiaUnsupported
                    | ResumeStatus::UiaTimeout
                    | ResumeStatus::ResumeFailed
                    | ResumeStatus::ManualIntervention
            )
        });
        let next_resume_at = pending_resumes
            .iter()
            .filter(|r| r.can_auto_resume && r.status.is_waiting_trigger())
            .map(|r| r.next_attempt_at)
            .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

        let tray_color = if eff_state == EffectivePowerState::PowerRequestFailed
            || self.power_request_error.is_some()
            || self.last_error.is_some()
            || has_resume_failure
        {
            TrayColor::Red
        } else if eff_state.is_keeping_awake() && self.power.is_active() {
            TrayColor::Green
        } else if has_pending_resume {
            TrayColor::Yellow
        } else {
            TrayColor::Gray
        };

        StatusSnapshot {
            version: VERSION.to_string(),
            updated_at: now_ts,
            effective_power_state: eff_state,
            power_request_error: self.power_request_error.clone(),
            preventing_sleep: self.power.is_active(),
            prevent_reason: reason,
            power_paused: self.power_paused,
            temp_hold_started_at: self.temp_hold_started_at,
            manual_hold_until: self.manual_hold_until,
            tray_color,
            total_active_tasks,
            codex,
            antigravity,
            detection_sources: sources.into_iter().collect(),
            tasks: self.tasks.values().cloned().collect(),
            auto_resume_enabled: self.config.auto_resume_enabled,
            allow_desktop_lock_fork: false,
            quota_wait_mode: self.config.quota_wait_mode,
            codex_execution_mode: CodexExecutionMode::DesktopUia,
            pending_resumes: pending_resumes.to_vec(),
            next_resume_at,
            last_error: self.last_error.clone(),
            last_wake_source: self.last_wake_source.clone(),
        }
    }

    fn summarize_agent(&self, agent: AgentKind, hooks_installed: bool) -> AgentSummary {
        let tasks: Vec<&TaskRecord> = self
            .tasks
            .values()
            .filter(|t| t.agent == agent && t.state.keeps_awake())
            .collect();
        let mut sources = BTreeSet::new();
        for t in &tasks {
            sources.insert(t.source.label_zh().to_string());
        }
        let state_label = if let Some(first) = tasks.first() {
            if tasks.len() == 1 {
                first.state.label_zh().to_string()
            } else {
                format!(
                    "{} 个任务运行中（{}等）",
                    tasks.len(),
                    first.state.label_zh()
                )
            }
        } else {
            "空闲".to_string()
        };
        AgentSummary {
            running: !tasks.is_empty(),
            active_task_count: tasks.len(),
            state_label,
            sources: sources.into_iter().collect(),
            hooks_installed,
        }
    }
}

/// 识别额度/限流错误信息（Codex 与 Antigravity 通用）。
pub fn is_quota_error_message(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "usage_limit_exceeded",
        "usage limit",
        "rate_limit_exceeded",
        "rate limit reached",
        "quota exceeded",
        "resource_exhausted",
        "insufficient_quota",
        "hit your usage limit",
        "too many requests",
        "额度耗尽",
        "配额已用尽",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn short_id(id: &str) -> &str {
    if id.len() > 12 {
        &id[..12]
    } else {
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::power::FakePower;
    use std::sync::{Arc, Mutex};

    struct TestEnv {
        clock: Arc<Mutex<f64>>,
        alive_pids: Arc<Mutex<Vec<(i32, String)>>>,
        power: FakePower,
        reg: TaskRegistry,
    }

    impl TestEnv {
        fn new() -> Self {
            let clock = Arc::new(Mutex::new(1_000_000.0));
            let alive_pids = Arc::new(Mutex::new(vec![
                (100, "start-100".to_string()),
                (200, "start-200".to_string()),
                (300, "bg-300".to_string()),
            ]));
            let power = FakePower::default();
            let c = clock.clone();
            let a = alive_pids.clone();
            let reg = TaskRegistry::with_providers(
                Box::new(power.clone()),
                AppConfig::default(),
                Box::new(move || *c.lock().unwrap()),
                Box::new(move |pid| {
                    a.lock()
                        .unwrap()
                        .iter()
                        .find(|(p, _)| *p == pid)
                        .map(|(_, id)| id.clone())
                }),
            );
            Self {
                clock,
                alive_pids,
                power,
                reg,
            }
        }

        fn advance(&self, secs: f64) {
            *self.clock.lock().unwrap() += secs;
        }

        fn make_ev(agent: AgentKind, sid: &str, name: &str, pid: Option<i32>) -> AgentEventPayload {
            AgentEventPayload {
                agent,
                session_id: sid.to_string(),
                event_name: name.to_string(),
                state: None,
                source: DetectionSource::ReliableHook,
                title: None,
                cwd: Some("E:\\ProjectA".to_string()),
                detail: None,
                process_id: pid,
                background_pids: Vec::new(),
                event_time: None,
                quota_reset_at: None,
                reset_time_source: None,
                quota_window_kind: None,
                error_message: None,
                fully_idle: None,
                model: None,
                client_kind: None,
                execution_mode: None,
            }
        }
    }

    #[test]
    fn independent_agents_and_30s_grace() {
        let mut env = TestEnv::new();
        // 空闲允许睡眠
        assert!(!env.power.active());

        // Codex 启动 -> 立即防睡眠
        env.reg.ingest_event(
            TestEnv::make_ev(AgentKind::Codex, "c1", "UserPromptSubmit", Some(100)),
            &[],
        );
        assert!(env.power.active());

        // Antigravity 同时启动
        env.reg.ingest_event(
            TestEnv::make_ev(AgentKind::Antigravity, "a1", "PreInvocation", Some(200)),
            &[],
        );
        assert_eq!(env.reg.snapshot(&[]).total_active_tasks, 2);

        // Codex 结束 -> 30s 复核，且 Antigravity 仍在运行 -> 保持防睡眠
        env.reg.ingest_event(
            TestEnv::make_ev(AgentKind::Codex, "c1", "Stop", Some(100)),
            &[],
        );
        env.advance(31.0);
        env.reg.tick(&[]);
        assert!(env.power.active());
        assert_eq!(env.reg.snapshot(&[]).codex.active_task_count, 0);
        assert_eq!(env.reg.snapshot(&[]).antigravity.active_task_count, 1);

        // Antigravity 结束 -> 29s 内仍保持防睡眠，30s 后释放
        env.reg.ingest_event(
            TestEnv::make_ev(AgentKind::Antigravity, "a1", "Stop", Some(200)),
            &[],
        );
        env.advance(29.0);
        env.reg.tick(&[]);
        assert!(env.power.active(), "30 秒复核期内不得过早释放");
        env.advance(2.0);
        env.reg.tick(&[]);
        assert!(!env.power.active(), "全部任务结束后必须释放电源请求");
    }

    #[test]
    fn process_crash_cleans_task_but_preserves_running_background_subtask() {
        let mut env = TestEnv::new();
        let mut ev = TestEnv::make_ev(AgentKind::Codex, "c2", "PreToolUse", Some(100));
        ev.background_pids = vec![300];
        env.reg.ingest_event(ev, &[]);
        assert!(env.power.active());

        // 主进程 100 崩溃退出，但后台子任务 300 仍在运行
        env.alive_pids.lock().unwrap().retain(|(p, _)| *p != 100);
        env.reg.tick(&[]);
        assert!(env.power.active(), "关联后台子任务仍在执行时应继续保持唤醒");

        // 后台子任务 300 结束后，经过 30s 复核释放
        env.alive_pids.lock().unwrap().retain(|(p, _)| *p != 300);
        env.reg.tick(&[]);
        env.advance(31.0);
        env.reg.tick(&[]);
        assert!(!env.power.active());
    }

    #[test]
    fn pid_reuse_is_detected() {
        let mut env = TestEnv::new();
        env.reg.ingest_event(
            TestEnv::make_ev(AgentKind::Codex, "c3", "UserPromptSubmit", Some(100)),
            &[],
        );
        assert!(env.power.active());

        // 同 PID 100 被新进程复用（创建时间指纹改变）
        {
            let mut list = env.alive_pids.lock().unwrap();
            list.retain(|(p, _)| *p != 100);
            list.push((100, "reused-100-new-start".to_string()));
        }
        env.reg.tick(&[]);
        assert!(!env.power.active(), "PID 复用后原任务必须被清理");
    }

    #[test]
    fn duplicate_and_out_of_order_events_are_safe() {
        let mut env = TestEnv::new();
        let start_t = env.reg.current_time();
        let mut s1 = TestEnv::make_ev(AgentKind::Codex, "c4", "UserPromptSubmit", Some(100));
        s1.event_time = Some(start_t);
        env.reg.ingest_event(s1.clone(), &[]);
        env.reg.ingest_event(s1, &[]);
        assert_eq!(env.reg.snapshot(&[]).total_active_tasks, 1);

        // 10 秒后收到新工具事件，接着收到一个旧时间戳的 Stop 乱序事件 -> 应忽略
        env.advance(10.0);
        let mut tool = TestEnv::make_ev(AgentKind::Codex, "c4", "PreToolUse", Some(100));
        tool.event_time = Some(start_t + 10.0);
        env.reg.ingest_event(tool, &[]);

        let mut stale_stop = TestEnv::make_ev(AgentKind::Codex, "c4", "Stop", Some(100));
        stale_stop.event_time = Some(start_t + 2.0);
        env.reg.ingest_event(stale_stop, &[]);
        assert_eq!(env.reg.snapshot(&[]).tasks[0].state, TaskState::RunningTool);
    }

    #[test]
    fn quota_exhausted_releases_sleep_in_mode_a_and_keeps_in_mode_b() {
        let mut env = TestEnv::new();
        env.reg.ingest_event(
            TestEnv::make_ev(AgentKind::Codex, "c5", "UserPromptSubmit", Some(100)),
            &[],
        );
        assert!(env.power.active());

        let mut q = TestEnv::make_ev(AgentKind::Codex, "c5", "task_complete", Some(100));
        q.error_message = Some("You've hit your usage limit. usage_limit_exceeded".to_string());
        q.quota_reset_at = Some(1_003_600.0);
        env.reg.ingest_event(q, &[]);
        let q_events = env.reg.drain_quota_events();
        assert_eq!(q_events.len(), 1);
        assert!(
            !env.power.active(),
            "模式 A 额度等待期间应释放防睡眠允许睡眠"
        );

        // 若用户主动切换至保持唤醒策略，则立即持有系统唤醒请求
        env.reg
            .set_sleep_policy(QuotaWaitMode::ReliableResume, &[])
            .unwrap();
        assert!(
            env.power.active(),
            "切换到保持唤醒策略后即使无任务也必须立即保持唤醒"
        );
        assert_eq!(
            env.reg.snapshot(&[]).effective_power_state,
            EffectivePowerState::ManualKeepAwake
        );
    }

    #[test]
    fn antigravity_hook_task_releases_when_official_db_confirms_idle() {
        let mut env = TestEnv::new();
        // 1. Antigravity Hook 启动任务（source = ReliableHook，绑定常驻 language_server PID=200）
        env.reg.ingest_event(
            TestEnv::make_ev(AgentKind::Antigravity, "agy-1", "PreInvocation", Some(200)),
            &[],
        );
        assert!(env.power.active());

        // 2. 1 秒内官方 DB 尚未刷盘（仍为空集）-> 6 秒防抖期内不得误清
        env.advance(2.0);
        env.reg.sync_antigravity_official_active(&[], &[]);
        assert_eq!(
            env.reg.snapshot(&[]).tasks[0].state,
            TaskState::RunningReasoning
        );

        // 3. 即使 Stop Hook 丢失，超过 6 秒后官方 DB 仍确认空闲 -> 必须转入 30s FinishingGrace
        env.advance(6.0);
        env.reg.sync_antigravity_official_active(&[], &[]);
        assert_eq!(
            env.reg.snapshot(&[]).tasks[0].state,
            TaskState::FinishingGrace
        );

        // 4. 若 1 秒后收到延迟刷盘的 DB RUNNING -> 6s 窗口内不得将刚进入复核的任务抢回运行态
        env.advance(1.0);
        env.reg.sync_antigravity_official_active(
            &[(
                "agy-1".to_string(),
                "Antigravity".to_string(),
                None,
                TaskState::RunningReasoning,
                Some(200),
            )],
            &[],
        );
        assert_eq!(
            env.reg.snapshot(&[]).tasks[0].state,
            TaskState::FinishingGrace
        );

        // 5. 30 秒复核到期 -> 必须释放电源请求，避免空闲时永远防睡眠
        env.advance(31.0);
        env.reg.tick(&[]);
        assert!(!env.power.active());
        assert_eq!(env.reg.snapshot(&[]).antigravity.active_task_count, 0);
    }
}
