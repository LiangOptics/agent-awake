//! 原生 Windows UI Automation (UIA) 桌面自动续跑引擎。
//!
//! 核心状态机：
//! `WAITING_FOR_RESET -> SYSTEM_RESUME -> WAITING_FOR_DISPLAY -> CHECK_SESSION_UNLOCKED
//!   -> FIND_TARGET_WINDOW -> VERIFY_TARGET_SESSION -> INSPECT_UI_STATE
//!   -> FIND_CONTINUE_BUTTON -> INVOKE_CONTINUE -> VERIFY_GENERATION -> RUNNING -> COMPLETED`
//!
//! 异常与保护状态：
//! `WAITING_FOR_UNLOCK`, `TARGET_NOT_FOUND`, `TARGET_UNVERIFIED`, `UIA_UNSUPPORTED`,
//! `UIA_TIMEOUT`, `RESUME_FAILED`, `MANUAL_INTERVENTION`, `RETRY_WAIT`, `CANCELLED`
//!
//! 严格安全限制（v0.2.1）：
//! - 彻底移除 `codex exec resume`、`codex exec fork` 与 CLI 无人值守模式；
//! - 绝不强杀 Codex Desktop / Antigravity，绝不删除 writer lock，绝不修改内部数据库；
//! - 绝不绕过 Windows 锁屏或输入密码；锁屏时进入 `WAITING_FOR_UNLOCK`；
//! - 绝不向未通过多重核验或存在多候选歧义的会话发送任何内容；
//! - 绝不因 UIA 不可用而回退到 CLI 或使用屏幕坐标盲点；
//! - 绝不把点击按钮或发送 Enter 当作成功，必须在 5–30 秒内通过 UIA 核实进入生成态；
//! - 绝不因响应慢而重复点击或重复发送“继续”。

use crate::config::{log_error, log_info, log_warn, pending_resumes_path, AppConfig};
use crate::models::*;
use crate::registry::{QuotaInterruptionEvent, TaskRegistry};
use crate::scheduler::{WakeScheduler, WindowsTaskScheduler};
use crate::system::NamedMutexGuard;
use crate::uia::{
    adapter_for, execute_uia_resume_action, verify_generation_started, write_uia_audit_report,
    SessionLockState, TargetMatchOutcome, TargetSessionSpec, UiSessionInspection, UiaActionResult,
    UiaBackend, WindowsUiaBackend,
};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 临时网络错误有限退避序列（秒）：1 分钟 -> 3 分钟 -> 5 分钟，最多 3 次。
pub const NETWORK_BACKOFF_SECS: [u64; 3] = [60, 180, 300];

/// 跨进程调度器命名互斥锁名称（防止多个 Windows 计划任务或并发触发同时执行）。
pub const SCHEDULER_MUTEX_NAME: &str = r"Local\AgentAwake_ResumeScheduler_Mutex";

/// 判断目标唤醒时间是否超出自动唤醒安全跨度（默认 > 24 小时，疑似周限额时间，告警并不自动注册数天后的计划任务）。
pub fn exceeds_auto_wake_horizon(target_ts: f64, now_ts: f64, config: &AppConfig) -> bool {
    config.max_auto_wake_horizon_secs > 0
        && target_ts > now_ts + config.max_auto_wake_horizon_secs as f64
}

/// 供托盘弹出的高价值通知事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeNotification {
    pub title: String,
    pub body: String,
    pub is_error: bool,
}

/// 额度恢复核查结果（仅用于只读额度状态与网络错误分类）。
#[derive(Clone, Debug, PartialEq)]
pub enum QuotaCheckOutcome {
    Ready,
    StillExhausted {
        next_reset_at: Option<f64>,
        window_kind: QuotaWindowKind,
        reason: String,
    },
    /// 401 / 403 / 无明确重置时间的 429：立即熔断，禁止盲目重试。
    CircuitBreak {
        error_class: ResumeErrorClass,
        reason: String,
    },
    /// 临时网络错误：执行 1 / 3 / 5 分钟有限退避（最多 3 次）。
    TransientNetwork {
        reason: String,
    },
    Unknown,
}

/// 可注入的只读额度核查提供器（隔离测试时使用 Mock，真实运行时可选调用只读额度检查）。
pub trait QuotaChecker: Send + Sync {
    fn check_quota(
        &self,
        rec: &PendingResume,
        config: &AppConfig,
        now_ts: f64,
    ) -> QuotaCheckOutcome;
}

/// 真实只读额度核查器（按官方重置时间校验是否已到恢复窗口，不调用任何 CLI 续跑或修改内部状态）。
#[derive(Default)]
pub struct LiveQuotaChecker;

impl QuotaChecker for LiveQuotaChecker {
    fn check_quota(
        &self,
        rec: &PendingResume,
        _config: &AppConfig,
        now_ts: f64,
    ) -> QuotaCheckOutcome {
        if let Some(reset_at) = rec.quota_reset_at {
            if now_ts < reset_at {
                return QuotaCheckOutcome::StillExhausted {
                    next_reset_at: Some(reset_at),
                    window_kind: rec.quota_window_kind,
                    reason: format!("官方额度窗口预计于 {} 重置", format_local_time(reset_at)),
                };
            }
        }
        QuotaCheckOutcome::Ready
    }
}

/// 测试用恒定就绪额度核查器。
#[derive(Default)]
pub struct AlwaysReadyQuotaChecker;

impl QuotaChecker for AlwaysReadyQuotaChecker {
    fn check_quota(
        &self,
        _rec: &PendingResume,
        _config: &AppConfig,
        _now_ts: f64,
    ) -> QuotaCheckOutcome {
        QuotaCheckOutcome::Ready
    }
}

/// 错误文本分类（保留严格 401/403/429 熔断与临时网络有限退避分类）。
pub fn classify_resume_error(text: &str) -> ResumeErrorClass {
    let lower = text.to_ascii_lowercase();
    if lower.contains("401") || lower.contains("unauthorized") || lower.contains("invalid_api_key")
    {
        return ResumeErrorClass::AuthUnauthorized;
    }
    if lower.contains("403") || lower.contains("forbidden") || lower.contains("account suspended") {
        return ResumeErrorClass::AuthForbidden;
    }
    if lower.contains("approval") || lower.contains("permission") || lower.contains("人工审批")
    {
        return ResumeErrorClass::ApprovalRequired;
    }
    if lower.contains("usage_limit_exceeded")
        || lower.contains("usage limit")
        || lower.contains("quota exceeded")
        || lower.contains("resource_exhausted")
        || lower.contains("额度耗尽")
    {
        return ResumeErrorClass::QuotaExhausted429;
    }
    if lower.contains("429") || lower.contains("too many requests") || lower.contains("rate limit")
    {
        return ResumeErrorClass::RateLimitAmbiguous429;
    }
    if lower.contains("502")
        || lower.contains("503")
        || lower.contains("504")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("connection reset")
        || lower.contains("dns")
        || lower.contains("network")
        || lower.contains("proxy")
    {
        return ResumeErrorClass::TransientNetwork;
    }
    ResumeErrorClass::Unknown
}

pub fn classify_quota_window(reason: &str, reset_at: Option<f64>, now_ts: f64) -> QuotaWindowKind {
    let lower = reason.to_ascii_lowercase();
    let has_5h = lower.contains("5 hour") || lower.contains("5-hour") || lower.contains("5小时");
    let has_week = lower.contains("weekly") || lower.contains("week") || lower.contains("每周");
    if has_5h && has_week {
        return QuotaWindowKind::Both;
    }
    if has_week {
        return QuotaWindowKind::Weekly;
    }
    if has_5h {
        return QuotaWindowKind::FiveHour;
    }
    if let Some(ts) = reset_at {
        if ts - now_ts > 86_400.0 {
            return QuotaWindowKind::Weekly;
        }
        return QuotaWindowKind::FiveHour;
    }
    QuotaWindowKind::Unknown
}

/// 生成单周期随机 Jitter 延迟（秒，默认 2–10 分钟 = 120–600 秒）。
fn generate_jitter_secs(min_secs: u64, max_secs: u64, seed_text: &str, anchor: i64) -> u64 {
    let lo = min_secs.min(max_secs);
    let hi = max_secs.max(min_secs);
    if lo == hi {
        return lo;
    }
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    seed_text.hash(&mut h);
    anchor.hash(&mut h);
    (now().to_bits()).hash(&mut h);
    let span = hi - lo + 1;
    lo + (h.finish() % span)
}

/// 计算唤醒稳定延迟（秒，默认 30–60 秒）。
fn compute_wake_stabilize_secs(config: &AppConfig) -> f64 {
    let lo = config.wake_stabilize_min_secs.max(30);
    let hi = config.wake_stabilize_max_secs.max(lo).min(60);
    ((lo + hi) / 2) as f64
}

/// 内存中维护的待验证基线（用于在 `VERIFY_GENERATION` 阶段 5–30 秒观察期内做 UIA 前后对比）。
#[derive(Clone, Debug)]
struct VerifyBaseline {
    before: UiSessionInspection,
    last_checked_at: f64,
}

/// 统一的 Windows UIA 自动续跑管理器。
pub struct ResumeManager {
    store_path: PathBuf,
    cli_exe: PathBuf,
    scheduler: Arc<dyn WakeScheduler>,
    uia: Arc<dyn UiaBackend>,
    quota_checker: Arc<dyn QuotaChecker>,
    records: Vec<PendingResume>,
    verify_baselines: HashMap<String, VerifyBaseline>,
    /// 测试隔离时可缩短 `VERIFY_GENERATION` 最小观察等待（生产默认 5 秒）。
    pub verify_min_wait_secs: f64,
    /// 测试隔离时可跳过工作目录存在性检查。
    pub skip_cwd_exists_check: bool,
    /// 隔离测试模式（禁用跨进程全局互斥锁，避免与真实守护进程互相阻塞）。
    pub isolate_mutex: bool,
}

impl ResumeManager {
    /// 生产环境构造：绑定真实 `WindowsTaskScheduler` + 原生 COM `WindowsUiaBackend` + `LiveQuotaChecker`。
    pub fn default_live(cli_exe: PathBuf) -> Self {
        Self::new(
            pending_resumes_path(),
            cli_exe,
            Arc::new(WindowsTaskScheduler),
            Arc::new(WindowsUiaBackend),
            Arc::new(LiveQuotaChecker),
        )
    }

    pub fn new(
        store_path: PathBuf,
        cli_exe: PathBuf,
        scheduler: Arc<dyn WakeScheduler>,
        uia: Arc<dyn UiaBackend>,
        quota_checker: Arc<dyn QuotaChecker>,
    ) -> Self {
        let mut records = Self::load_records(&store_path);
        // 兼容迁移旧版记录：统一设为 DesktopUia，不再保留遗留 CLI/Fork 标记
        let mut migrated = false;
        for r in &mut records {
            if r.execution_mode != CodexExecutionMode::DesktopUia {
                r.execution_mode = CodexExecutionMode::DesktopUia;
                migrated = true;
            }
            if r.current_run_is_fork || r.fork_attempted {
                r.current_run_is_fork = false;
                migrated = true;
            }
            if r.target_session_title.is_none() && !r.minimal_context.trim().is_empty() {
                r.target_session_title = Some(r.minimal_context.clone());
                migrated = true;
            }
        }
        let mgr = Self {
            store_path,
            cli_exe,
            scheduler,
            uia,
            quota_checker,
            records,
            verify_baselines: HashMap::new(),
            verify_min_wait_secs: 5.0,
            skip_cwd_exists_check: false,
            isolate_mutex: false,
        };
        if migrated {
            mgr.persist();
        }
        mgr
    }

    pub fn records(&self) -> &[PendingResume] {
        &self.records
    }

    pub fn uia_backend(&self) -> Arc<dyn UiaBackend> {
        self.uia.clone()
    }

    fn load_records(path: &Path) -> Vec<PendingResume> {
        let Ok(bytes) = fs::read(path) else {
            return Vec::new();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    fn persist(&self) {
        if let Ok(text) = serde_json::to_string_pretty(&self.records) {
            let _ = write_atomically(&self.store_path, format!("{text}\n").as_bytes());
        }
    }

    /// 登记一条新的额度耗尽待续跑记录（保存完整目标会话防误发指纹，持久化单周期 Jitter）。
    pub fn enqueue_quota_event(
        &mut self,
        ev: QuotaInterruptionEvent,
        config: &AppConfig,
        now_ts: f64,
    ) -> Option<ResumeNotification> {
        // 同一 session_id 已有未完成待恢复任务时，仅刷新重置时间与上下文，绝不重复入队
        let base_reset = ev
            .quota_reset_at
            .unwrap_or(now_ts + config.fallback_retry_interval_secs as f64);
        let cycle_anchor = base_reset.floor() as i64;

        let target_folder = ev
            .cwd
            .trim_end_matches(['\\', '/'])
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        let mut keywords = Vec::new();
        if target_folder.len() >= 2 {
            keywords.push(target_folder.clone());
        }
        if !ev.minimal_context.trim().is_empty() && !keywords.contains(&ev.minimal_context) {
            keywords.push(ev.minimal_context.clone());
        }

        // 只读探测当前目标应用进程路径（辅助后续校验，不阻塞 UI）
        let detected_app_path = self
            .uia
            .inspect_app_windows(ev.client)
            .ok()
            .and_then(|wins| {
                wins.first()
                    .map(|w| (w.executable_path.clone(), w.window_title.clone()))
            });

        if let Some(existing) = self
            .records
            .iter_mut()
            .find(|r| r.session_id == ev.session_id && r.status.is_pending())
        {
            let cycle_changed = existing.jitter_cycle_anchor != Some(cycle_anchor);
            if cycle_changed {
                let jitter = generate_jitter_secs(
                    config.quota_jitter_min_secs,
                    config.quota_jitter_max_secs,
                    &existing.session_id,
                    cycle_anchor,
                );
                existing.jitter_delay_secs = Some(jitter);
                existing.jitter_cycle_anchor = Some(cycle_anchor);
                existing.uia_action_dispatched = false;
                existing.uia_dispatched_at = None;
            }
            let jitter = existing
                .jitter_delay_secs
                .unwrap_or(config.quota_jitter_min_secs);
            existing.quota_reset_at = ev.quota_reset_at;
            existing.next_attempt_at =
                base_reset + config.reset_safety_buffer_secs as f64 + jitter as f64;
            existing.reason = ev.reason;
            if let Some((path, title)) = detected_app_path {
                if !path.is_empty() {
                    existing.target_app_path = Some(path);
                }
                if !title.is_empty() {
                    existing.target_window_title = Some(title);
                }
            }
            self.persist();
            self.sync_schedules_for_mode(config, now_ts);
            return None;
        }

        let jitter = generate_jitter_secs(
            config.quota_jitter_min_secs,
            config.quota_jitter_max_secs,
            &ev.session_id,
            cycle_anchor,
        );
        let next_attempt_at = base_reset + config.reset_safety_buffer_secs as f64 + jitter as f64;
        let can_auto = ev.client.supports_uia_resume();

        let rec = PendingResume {
            id: new_id(),
            client: ev.client,
            execution_mode: CodexExecutionMode::DesktopUia,
            session_id: ev.session_id.clone(),
            task_id: ev.task_id,
            cwd: ev.cwd,
            interrupted_at: ev.interrupted_at,
            reason: ev.reason.clone(),
            quota_reset_at: ev.quota_reset_at,
            reset_time_source: ev.reset_time_source,
            quota_window_kind: ev.quota_window_kind,
            minimal_context: ev.minimal_context.clone(),
            sandbox_policy: None,
            approval_mode: None,
            model: ev.model,
            codex_cli_version: None,
            retry_count: 0,
            max_retries: config.max_resume_retries.max(1),
            network_retry_count: 0,
            jitter_delay_secs: Some(jitter),
            jitter_cycle_anchor: Some(cycle_anchor),
            wake_stabilize_until: None,
            next_attempt_at,
            status: ResumeStatus::WaitingReset,
            can_auto_resume: can_auto,
            scheduler_task_name: None,
            app_server_pid: None,
            app_server_identity: None,
            cli_pid: None,
            fork_count: 0,
            fork_attempted: false,
            parent_session_id: None,
            forked_session_id: None,
            lock_recheck_count: 0,
            manual_retry_requested: false,
            current_run_is_fork: false,
            stdout_log_path: None,
            stderr_log_path: None,
            last_success_event: None,
            completed_at: None,
            last_error_class: None,
            last_error: None,
            checkpoint_completed_steps: Vec::new(),
            checkpoint_pending_steps: Vec::new(),
            requires_manual_fork_approval: false,
            target_app_path: detected_app_path
                .as_ref()
                .map(|(p, _)| p.clone())
                .filter(|s| !s.is_empty()),
            target_window_title: detected_app_path
                .as_ref()
                .map(|(_, t)| t.clone())
                .filter(|s| !s.is_empty()),
            target_session_title: (!ev.minimal_context.trim().is_empty())
                .then(|| ev.minimal_context.clone()),
            target_task_fingerprint: (!target_folder.is_empty()).then_some(target_folder),
            target_keywords: keywords,
            last_observed_ui_state: None,
            uia_action_dispatched: false,
            uia_dispatched_at: None,
            uia_last_transition_at: Some(now_ts),
        };

        log_info(
            "resume",
            &format!(
                "已登记 Desktop UIA 待续跑任务 [{}] 会话={} 预计恢复={} (Jitter={}s)",
                rec.client.display_zh(),
                &rec.session_id[..rec.session_id.len().min(12)],
                format_local_time(rec.next_attempt_at),
                jitter
            ),
        );
        let eta_str = format_local_time(rec.next_attempt_at);
        let client_lbl = rec.client.display_zh().to_string();
        self.records.push(rec);
        self.persist();
        self.sync_schedules_for_mode(config, now_ts);

        Some(ResumeNotification {
            title: format!("{client_lbl} 额度耗尽，已安排 UIA 自动续跑"),
            body: format!("预计 {eta_str}（含防并发 Jitter）通过 Windows UIA 续跑原会话。"),
            is_error: false,
        })
    }

    /// 供测试或手工注入完整 `PendingResume` 记录（不触发真实外部副作用）。
    pub fn insert_record_for_test(&mut self, rec: PendingResume) {
        self.records.push(rec);
        self.persist();
    }

    /// 系统从睡眠/休眠恢复时触发 `SYSTEM_RESUME`（等待 30–60 秒稳定，避免网络和桌面尚未就绪）。
    pub fn on_system_wake(&mut self, now_ts: f64, config: &AppConfig) {
        let settle = compute_wake_stabilize_secs(config);
        let mut changed = false;
        for rec in &mut self.records {
            if !rec.can_auto_resume {
                continue;
            }
            if matches!(
                rec.status,
                ResumeStatus::WaitingReset | ResumeStatus::RetryWait
            ) && rec.next_attempt_at <= now_ts + 120.0
            {
                rec.status = ResumeStatus::SystemResume;
                rec.wake_stabilize_until = Some(now_ts + settle);
                rec.uia_last_transition_at = Some(now_ts);
                changed = true;
                log_info(
                    "resume",
                    &format!(
                        "系统唤醒触发 SYSTEM_RESUME：会话 {} 进入唤醒稳定等待 ({}s)",
                        &rec.session_id[..rec.session_id.len().min(12)],
                        settle as u64
                    ),
                );
            }
        }
        if changed {
            self.persist();
        }
    }

    /// 根据当前睡眠策略与 `auto_resume_enabled` 同步 Windows Task Scheduler (`WakeToRun`) 唤醒任务。
    /// 升级迁移后确保不会遗留旧 CLI 计划任务。
    pub fn sync_schedules_for_mode(&mut self, config: &AppConfig, now_ts: f64) {
        let mut changed = false;
        for rec in &mut self.records {
            let needs_wake_task = config.auto_resume_enabled
                && config.quota_wait_mode == QuotaWaitMode::EnergySaving
                && rec.can_auto_resume
                && matches!(
                    rec.status,
                    ResumeStatus::WaitingReset | ResumeStatus::RetryWait
                )
                && rec.next_attempt_at > now_ts
                && !exceeds_auto_wake_horizon(rec.next_attempt_at, now_ts, config);

            if needs_wake_task {
                if let Ok(task_name) =
                    self.scheduler
                        .schedule_resume_wake(&rec.id, rec.next_attempt_at, &self.cli_exe)
                {
                    if rec.scheduler_task_name.as_deref() != Some(&task_name) {
                        rec.scheduler_task_name = Some(task_name);
                        changed = true;
                    }
                }
            } else if let Some(old_name) = rec.scheduler_task_name.take() {
                let _ = self.scheduler.delete_task(&old_name);
                changed = true;
            }
        }
        if changed {
            self.persist();
        }
    }

    /// 取消全部待恢复任务并删除其计划任务。
    pub fn cancel_all(&mut self) -> usize {
        let mut count = 0;
        for rec in &mut self.records {
            if rec.status.is_pending() || rec.status.is_attention_state() {
                rec.status = ResumeStatus::Canceled;
                if let Some(tn) = rec.scheduler_task_name.take() {
                    let _ = self.scheduler.delete_task(&tn);
                }
                self.verify_baselines.remove(&rec.id);
                count += 1;
            }
        }
        let _ = self.scheduler.delete_all_owned_tasks();
        if count > 0 {
            log_info("resume", &format!("用户已取消 {count} 个待恢复任务"));
            self.persist();
        }
        count
    }

    /// 用户手动点击「立即尝试恢复」：允许对等待中/失败/需人工处理的任务重新推进一次 UIA 流程。
    pub fn request_retry_now(&mut self, target_id: Option<&str>, now_ts: f64) -> usize {
        let mut count = 0;
        for rec in &mut self.records {
            if let Some(tid) = target_id {
                if rec.id != tid {
                    continue;
                }
            }
            let retryable = rec.can_auto_resume
                && !matches!(
                    rec.status,
                    ResumeStatus::Running
                        | ResumeStatus::Completed
                        | ResumeStatus::Canceled
                        | ResumeStatus::AlreadyResumedByClient
                );
            if retryable {
                rec.status = ResumeStatus::WaitingForDisplay;
                rec.next_attempt_at = now_ts;
                rec.wake_stabilize_until = None;
                rec.manual_retry_requested = true;
                rec.uia_action_dispatched = false;
                rec.uia_dispatched_at = None;
                rec.uia_last_transition_at = Some(now_ts);
                self.verify_baselines.remove(&rec.id);
                count += 1;
            }
        }
        if count > 0 {
            log_info(
                "resume",
                &format!("用户手动触发 {count} 个待恢复任务立即执行 UIA 续跑"),
            );
            self.persist();
        }
        count
    }

    /// 每秒调度推进：按完整 UIA 状态机推进所有到期任务，绝不阻塞 Win32 UI 线程。
    pub fn process_due(
        &mut self,
        now_ts: f64,
        config: &AppConfig,
        registry: &mut TaskRegistry,
    ) -> Vec<ResumeNotification> {
        let mut notes = Vec::new();
        if !config.auto_resume_enabled {
            let _ = registry.set_uia_display_wake(false, "");
            return notes;
        }

        let _mutex_guard: Option<NamedMutexGuard> = if !self.isolate_mutex {
            NamedMutexGuard::try_acquire(SCHEDULER_MUTEX_NAME, 0)
        } else {
            None
        };

        let mut changed = false;
        let indices: Vec<usize> = (0..self.records.len()).collect();

        for idx in indices {
            let status = self.records[idx].status;
            if !self.records[idx].can_auto_resume || !status.is_pending() {
                continue;
            }

            match status {
                ResumeStatus::WaitingReset | ResumeStatus::RetryWait => {
                    if now_ts < self.records[idx].next_attempt_at {
                        continue;
                    }
                    // 检查只读额度/网络状态（保留 401/403 熔断与 1/3/5m 有限网络退避）
                    let check = self
                        .quota_checker
                        .check_quota(&self.records[idx], config, now_ts);
                    match check {
                        QuotaCheckOutcome::CircuitBreak {
                            error_class,
                            reason,
                        } => {
                            let rec = &mut self.records[idx];
                            rec.status = ResumeStatus::ManualIntervention;
                            rec.last_error_class = Some(error_class);
                            rec.last_error = Some(reason.clone());
                            rec.uia_last_transition_at = Some(now_ts);
                            if let Some(tn) = rec.scheduler_task_name.take() {
                                let _ = self.scheduler.delete_task(&tn);
                            }
                            log_error(
                                "resume",
                                &format!("触发安全熔断 [{}]: {reason}", error_class.label_zh()),
                            );
                            notes.push(ResumeNotification {
                                title: format!("{} 自动续跑已熔断", rec.client.display_zh()),
                                body: reason,
                                is_error: true,
                            });
                            changed = true;
                            continue;
                        }
                        QuotaCheckOutcome::StillExhausted {
                            next_reset_at,
                            window_kind,
                            reason,
                        } => {
                            let rec = &mut self.records[idx];
                            let new_reset = next_reset_at
                                .unwrap_or(now_ts + config.fallback_retry_interval_secs as f64);
                            let anchor = new_reset.floor() as i64;
                            if rec.jitter_cycle_anchor != Some(anchor) {
                                let j = generate_jitter_secs(
                                    config.quota_jitter_min_secs,
                                    config.quota_jitter_max_secs,
                                    &rec.session_id,
                                    anchor,
                                );
                                rec.jitter_delay_secs = Some(j);
                                rec.jitter_cycle_anchor = Some(anchor);
                            }
                            let j = rec
                                .jitter_delay_secs
                                .unwrap_or(config.quota_jitter_min_secs);
                            rec.quota_reset_at = next_reset_at;
                            rec.quota_window_kind = window_kind;
                            rec.next_attempt_at =
                                new_reset + config.reset_safety_buffer_secs as f64 + j as f64;
                            rec.status = ResumeStatus::WaitingReset;
                            rec.last_error_class = Some(ResumeErrorClass::QuotaExhausted429);
                            rec.last_error = Some(reason);
                            rec.uia_last_transition_at = Some(now_ts);
                            changed = true;
                            continue;
                        }
                        QuotaCheckOutcome::TransientNetwork { reason } => {
                            let rec = &mut self.records[idx];
                            let n = rec.network_retry_count as usize;
                            if n < NETWORK_BACKOFF_SECS.len()
                                && rec.network_retry_count < config.max_network_retries
                            {
                                let backoff = NETWORK_BACKOFF_SECS[n];
                                rec.network_retry_count += 1;
                                rec.status = ResumeStatus::RetryWait;
                                rec.next_attempt_at = now_ts + backoff as f64;
                                rec.last_error_class = Some(ResumeErrorClass::TransientNetwork);
                                rec.last_error = Some(format!(
                                    "临时网络异常（第 {}/{} 次退避 {} 秒）: {reason}",
                                    rec.network_retry_count,
                                    config.max_network_retries.min(3),
                                    backoff
                                ));
                                rec.uia_last_transition_at = Some(now_ts);
                                log_warn("resume", rec.last_error.as_deref().unwrap_or(""));
                            } else {
                                rec.status = ResumeStatus::ManualIntervention;
                                rec.last_error_class = Some(ResumeErrorClass::TransientNetwork);
                                rec.last_error =
                                    Some(format!("网络退避重试次数已用尽，请人工处理: {reason}"));
                                notes.push(ResumeNotification {
                                    title: format!("{} 自动续跑网络失败", rec.client.display_zh()),
                                    body: rec.last_error.clone().unwrap_or_default(),
                                    is_error: true,
                                });
                            }
                            changed = true;
                            continue;
                        }
                        QuotaCheckOutcome::Ready | QuotaCheckOutcome::Unknown => {}
                    }

                    // 进入 WAITING_FOR_DISPLAY
                    self.records[idx].status = ResumeStatus::WaitingForDisplay;
                    self.records[idx].uia_last_transition_at = Some(now_ts);
                    log_info(
                        "resume",
                        &format!(
                            "状态流转 [{}]: WAITING_FOR_RESET -> WAITING_FOR_DISPLAY",
                            self.records[idx].client.display_zh()
                        ),
                    );
                    changed = true;
                    // 立即在同一轮继续执行桌面与 UIA 检测
                    if let Some(n) = self.advance_uia_pipeline(idx, now_ts, config, registry) {
                        notes.push(n);
                    }
                }
                ResumeStatus::SystemResume => {
                    let until = self.records[idx].wake_stabilize_until.unwrap_or(now_ts);
                    if now_ts < until {
                        continue;
                    }
                    self.records[idx].wake_stabilize_until = None;
                    self.records[idx].status = ResumeStatus::WaitingForDisplay;
                    self.records[idx].uia_last_transition_at = Some(now_ts);
                    log_info(
                        "resume",
                        &format!(
                            "唤醒稳定期满 [{}]: SYSTEM_RESUME -> WAITING_FOR_DISPLAY",
                            self.records[idx].client.display_zh()
                        ),
                    );
                    changed = true;
                    if let Some(n) = self.advance_uia_pipeline(idx, now_ts, config, registry) {
                        notes.push(n);
                    }
                }
                ResumeStatus::WaitingForUnlock => {
                    // 低频检查桌面是否已经由用户手动解锁（默认每 10 秒，绝不绕过锁屏）
                    let last_t = self.records[idx].uia_last_transition_at.unwrap_or(0.0);
                    if now_ts - last_t < 10.0 && !self.records[idx].manual_retry_requested {
                        continue;
                    }
                    self.records[idx].manual_retry_requested = false;
                    self.records[idx].uia_last_transition_at = Some(now_ts);
                    if let SessionLockState::Unlocked { desktop_name } =
                        self.uia.check_session_unlocked()
                    {
                        log_info(
                            "resume",
                            &format!("检测到桌面已解锁 ({desktop_name}): WAITING_FOR_UNLOCK -> WAITING_FOR_DISPLAY"),
                        );
                        self.records[idx].status = ResumeStatus::WaitingForDisplay;
                        self.records[idx].last_error = None;
                        changed = true;
                        if let Some(n) = self.advance_uia_pipeline(idx, now_ts, config, registry) {
                            notes.push(n);
                        }
                    }
                }
                ResumeStatus::WaitingForDisplay
                | ResumeStatus::CheckSessionUnlocked
                | ResumeStatus::FindTargetWindow
                | ResumeStatus::VerifyTargetSession
                | ResumeStatus::InspectUiState
                | ResumeStatus::FindContinueButton
                | ResumeStatus::InvokeContinue => {
                    changed = true;
                    if let Some(n) = self.advance_uia_pipeline(idx, now_ts, config, registry) {
                        notes.push(n);
                    }
                }
                ResumeStatus::VerifyGeneration => {
                    if let Some(n) = self.poll_verify_generation(idx, now_ts, config) {
                        notes.push(n);
                        changed = true;
                    } else if self.records[idx].status != ResumeStatus::VerifyGeneration {
                        changed = true;
                    }
                }
                ResumeStatus::Running => {
                    if let Some(n) = self.poll_running_completion(idx, now_ts) {
                        notes.push(n);
                        changed = true;
                    }
                }
                _ => {}
            }
        }

        // 仅当仍有任务处于需要亮屏的 UIA 交互阶段时维持临时 DisplayRequired；否则立即释放（不影响系统防睡眠）
        let any_needs_display = self
            .records
            .iter()
            .any(|r| r.can_auto_resume && r.status.needs_temp_display());
        if !any_needs_display {
            let _ = registry.set_uia_display_wake(false, "");
        }

        if changed {
            self.persist();
            self.sync_schedules_for_mode(config, now_ts);
        }
        registry.reconcile_power(&self.records);
        notes
    }

    /// 执行 `WAITING_FOR_DISPLAY -> CHECK_SESSION_UNLOCKED -> FIND_TARGET_WINDOW -> VERIFY_TARGET_SESSION
    /// -> INSPECT_UI_STATE -> FIND_CONTINUE_BUTTON -> INVOKE_CONTINUE -> VERIFY_GENERATION` 全链路。
    fn advance_uia_pipeline(
        &mut self,
        idx: usize,
        now_ts: f64,
        _config: &AppConfig,
        registry: &mut TaskRegistry,
    ) -> Option<ResumeNotification> {
        let client = self.records[idx].client;
        let adapter = adapter_for(client);

        // 1. WAITING_FOR_DISPLAY：仅临时申请 DisplayRequired（不绕过锁屏，结束后立即释放）
        self.records[idx].status = ResumeStatus::WaitingForDisplay;
        self.records[idx].uia_last_transition_at = Some(now_ts);
        if let Err(err) =
            registry.set_uia_display_wake(true, "Agent Awake: UIA auto-resume display wake")
        {
            log_warn(
                "uia",
                &format!("申请临时亮屏失败（继续检测解锁状态）: {err}"),
            );
        }

        // 2. CHECK_SESSION_UNLOCKED：严禁因屏幕亮起就认为已解锁，严禁操作锁屏界面
        self.records[idx].status = ResumeStatus::CheckSessionUnlocked;
        match self.uia.check_session_unlocked() {
            SessionLockState::Unlocked { desktop_name } => {
                log_info(
                    "uia",
                    &format!(
                        "桌面已解锁 ({desktop_name})，开始定位 {} 目标窗口",
                        adapter.app_name()
                    ),
                );
            }
            SessionLockState::Locked { reason } | SessionLockState::Unknown { reason } => {
                let rec = &mut self.records[idx];
                rec.status = ResumeStatus::WaitingForUnlock;
                rec.last_error_class = Some(ResumeErrorClass::SessionLocked);
                rec.last_error = Some(reason.clone());
                rec.uia_last_transition_at = Some(now_ts);
                log_warn("uia", &format!("进入 WAITING_FOR_UNLOCK: {reason}"));
                return Some(ResumeNotification {
                    title: format!("{} 自动续跑等待桌面解锁", rec.client.display_zh()),
                    body: format!("{reason}；解锁后将自动继续 UIA 检测。"),
                    is_error: false,
                });
            }
        }

        // 3. FIND_TARGET_WINDOW：每次恢复均重新枚举并定位窗口，绝不依赖旧 HWND
        self.records[idx].status = ResumeStatus::FindTargetWindow;
        let windows = match self.uia.inspect_app_windows(client) {
            Ok(w) => w,
            Err(err) => {
                let rec = &mut self.records[idx];
                rec.status = ResumeStatus::ManualIntervention;
                rec.last_error_class = Some(ResumeErrorClass::UiaUnsupported);
                rec.last_error = Some(format!(
                    "Windows UIA 读取失败（已禁止盲目输入，请人工继续）: {err}"
                ));
                rec.uia_last_transition_at = Some(now_ts);
                log_error("uia", rec.last_error.as_deref().unwrap_or(""));
                return Some(ResumeNotification {
                    title: format!("{} UIA 读取失败，需人工处理", rec.client.display_zh()),
                    body: rec.last_error.clone().unwrap_or_default(),
                    is_error: true,
                });
            }
        };

        // 4. VERIFY_TARGET_SESSION：严格多重核验，防止发错会话
        self.records[idx].status = ResumeStatus::VerifyTargetSession;
        let spec = TargetSessionSpec::from_pending(&self.records[idx]);
        let target_window = match adapter.verify_target_session(&windows, &spec) {
            TargetMatchOutcome::Matched {
                window,
                match_evidence,
            } => {
                log_info("uia", &format!("目标会话核验通过: {match_evidence}"));
                self.records[idx].target_window_title = Some(window.window_title.clone());
                if !window.executable_path.is_empty() {
                    self.records[idx].target_app_path = Some(window.executable_path.clone());
                }
                window
            }
            TargetMatchOutcome::TargetNotFound { reason } => {
                let rec = &mut self.records[idx];
                rec.status = ResumeStatus::TargetNotFound;
                rec.last_error_class = Some(ResumeErrorClass::ThreadNotFound);
                rec.last_error = Some(reason.clone());
                rec.uia_last_transition_at = Some(now_ts);
                log_warn("uia", &format!("进入 TARGET_NOT_FOUND: {reason}"));
                return Some(ResumeNotification {
                    title: format!("未找到 {} 窗口", rec.client.display_zh()),
                    body: format!("{reason}；已停止自动续跑（不回退 CLI）。"),
                    is_error: true,
                });
            }
            TargetMatchOutcome::TargetUnverified { reason } => {
                let rec = &mut self.records[idx];
                rec.status = ResumeStatus::TargetUnverified;
                rec.last_error_class = Some(ResumeErrorClass::TargetUnverified);
                rec.last_error = Some(reason.clone());
                rec.uia_last_transition_at = Some(now_ts);
                log_warn(
                    "uia",
                    &format!("进入 TARGET_UNVERIFIED（禁止发送任何内容）: {reason}"),
                );
                return Some(ResumeNotification {
                    title: format!("{} 目标会话无法确认，已中止续跑", rec.client.display_zh()),
                    body: reason,
                    is_error: true,
                });
            }
            TargetMatchOutcome::UiaUnsupported { reason } => {
                let _ = write_uia_audit_report(self.uia.as_ref());
                let rec = &mut self.records[idx];
                rec.status = ResumeStatus::UiaUnsupported;
                rec.last_error_class = Some(ResumeErrorClass::UiaUnsupported);
                rec.last_error = Some(reason.clone());
                rec.uia_last_transition_at = Some(now_ts);
                log_warn("uia", &format!("进入 UIA_UNSUPPORTED: {reason}"));
                return Some(ResumeNotification {
                    title: format!("{} 界面不支持原生 UIA，请手动继续", rec.client.display_zh()),
                    body: reason,
                    is_error: true,
                });
            }
        };

        // 5. INSPECT_UI_STATE
        self.records[idx].status = ResumeStatus::InspectUiState;
        let inspection = adapter.inspect_ui_state(&target_window);
        self.records[idx].last_observed_ui_state = Some(inspection.summary.clone());
        log_info("uia", &format!("界面状态检测: {}", inspection.summary));

        // 若目标应用已经正在生成中，说明用户或应用已自行继续，直接跳过
        if inspection.is_generating {
            let rec = &mut self.records[idx];
            rec.status = ResumeStatus::AlreadyResumedByClient;
            rec.last_error = None;
            rec.uia_last_transition_at = Some(now_ts);
            if let Some(tn) = rec.scheduler_task_name.take() {
                let _ = self.scheduler.delete_task(&tn);
            }
            log_info(
                "uia",
                "目标会话当前已处于生成状态，标记 ALREADY_RESUMED_BY_CLIENT",
            );
            return Some(ResumeNotification {
                title: format!("{} 已自行继续运行", rec.client.display_zh()),
                body: "检测到目标会话正在生成中，已跳过重复续跑。".to_string(),
                is_error: false,
            });
        }

        // 硬防重复护栏：同一恢复周期内已经发送过一次继续动作，严禁再次点击或重发“继续”
        if self.records[idx].uia_action_dispatched {
            log_warn(
                "uia",
                "检测到本周期已发送过 UIA 续跑指令，严禁重复发送，转入人工确认",
            );
            self.records[idx].status = ResumeStatus::ManualIntervention;
            self.records[idx].last_error =
                Some("本周期已执行过一次 UIA 续跑动作，为防止重复发送已停止自动重试".to_string());
            return None;
        }

        // 6. FIND_CONTINUE_BUTTON & 7. INVOKE_CONTINUE（优先 Continue/Retry Invoke，其次空输入框回退）
        self.records[idx].status = ResumeStatus::FindContinueButton;
        self.records[idx].status = ResumeStatus::InvokeContinue;
        self.records[idx].retry_count += 1;

        match execute_uia_resume_action(self.uia.as_ref(), &target_window, &inspection) {
            UiaActionResult::InvokedButton {
                button_name,
                method,
            } => {
                let rec = &mut self.records[idx];
                rec.uia_action_dispatched = true;
                rec.uia_dispatched_at = Some(now_ts);
                rec.status = ResumeStatus::VerifyGeneration;
                rec.last_success_event = Some(format!("UIA 点击 `{button_name}` ({method})"));
                rec.last_error = None;
                rec.uia_last_transition_at = Some(now_ts);
                self.verify_baselines.insert(
                    rec.id.clone(),
                    VerifyBaseline {
                        before: inspection,
                        last_checked_at: now_ts,
                    },
                );
                log_info(
                    "uia",
                    &format!("已通过 {method} 点击按钮 `{button_name}`，进入 VERIFY_GENERATION（等待 5–30s 确认生成态）"),
                );
                None
            }
            UiaActionResult::SubmittedInput { method, text } => {
                let rec = &mut self.records[idx];
                rec.uia_action_dispatched = true;
                rec.uia_dispatched_at = Some(now_ts);
                rec.status = ResumeStatus::VerifyGeneration;
                rec.last_success_event =
                    Some(format!("UIA 输入 `{text}` 并发送单次 Enter ({method})"));
                rec.last_error = None;
                rec.uia_last_transition_at = Some(now_ts);
                self.verify_baselines.insert(
                    rec.id.clone(),
                    VerifyBaseline {
                        before: inspection,
                        last_checked_at: now_ts,
                    },
                );
                log_info(
                    "uia",
                    &format!("已通过 {method} 发送 `{text}`，进入 VERIFY_GENERATION（等待 5–30s 确认生成态）"),
                );
                None
            }
            UiaActionResult::Aborted {
                reason,
                needs_manual,
            } => {
                let rec = &mut self.records[idx];
                rec.status = if needs_manual {
                    ResumeStatus::ManualIntervention
                } else {
                    ResumeStatus::AlreadyResumedByClient
                };
                rec.last_error = Some(reason.clone());
                rec.uia_last_transition_at = Some(now_ts);
                log_warn("uia", &format!("中止自动输入: {reason}"));
                Some(ResumeNotification {
                    title: format!("{} 自动续跑已中止，请人工继续", rec.client.display_zh()),
                    body: reason,
                    is_error: needs_manual,
                })
            }
            UiaActionResult::Failed { reason } => {
                let rec = &mut self.records[idx];
                rec.status = ResumeStatus::ResumeFailed;
                rec.last_error_class = Some(classify_resume_error(&reason));
                rec.last_error = Some(reason.clone());
                rec.uia_last_transition_at = Some(now_ts);
                log_error("uia", &format!("UIA 续跑动作失败: {reason}"));
                Some(ResumeNotification {
                    title: format!("{} UIA 自动续跑失败", rec.client.display_zh()),
                    body: reason,
                    is_error: true,
                })
            }
        }
    }

    /// 8. VERIFY_GENERATION：点击或发送后等待 5–30 秒，使用 UIA 核实是否真正进入生成态。
    ///    绝不重复点击或重复发送“继续”碰运气！
    fn poll_verify_generation(
        &mut self,
        idx: usize,
        now_ts: f64,
        config: &AppConfig,
    ) -> Option<ResumeNotification> {
        let rec_id = self.records[idx].id.clone();
        let client = self.records[idx].client;
        let dispatched_at = self.records[idx].uia_dispatched_at.unwrap_or(now_ts);
        let timeout_secs = config.startup_verify_timeout_secs.clamp(5, 30) as f64;
        let elapsed = now_ts - dispatched_at;

        // 首次至少等待 `verify_min_wait_secs`（生产默认 5 秒），给界面留出反馈时间
        if elapsed < self.verify_min_wait_secs {
            return None;
        }
        // 每 3 秒采样一次 UIA，避免高频轮询消耗 CPU
        if let Some(base) = self.verify_baselines.get_mut(&rec_id) {
            if now_ts - base.last_checked_at < 3.0 && elapsed < timeout_secs {
                return None;
            }
            base.last_checked_at = now_ts;
        }

        let adapter = adapter_for(client);
        let spec = TargetSessionSpec::from_pending(&self.records[idx]);
        let windows = match self.uia.inspect_app_windows(client) {
            Ok(w) => w,
            Err(err) => {
                if elapsed >= timeout_secs {
                    self.verify_baselines.remove(&rec_id);
                    let rec = &mut self.records[idx];
                    rec.status = ResumeStatus::UiaTimeout;
                    rec.last_error_class = Some(ResumeErrorClass::UiaTimeout);
                    rec.last_error = Some(format!("生成确认期间 UIA 读取失败: {err}"));
                    return Some(ResumeNotification {
                        title: format!("{} 续跑状态无法确认", rec.client.display_zh()),
                        body: rec.last_error.clone().unwrap_or_default(),
                        is_error: true,
                    });
                }
                return None;
            }
        };

        // 确认当前会话仍然是原目标会话
        let window = match adapter.verify_target_session(&windows, &spec) {
            TargetMatchOutcome::Matched { window, .. } => window,
            _ => {
                self.verify_baselines.remove(&rec_id);
                let rec = &mut self.records[idx];
                rec.status = ResumeStatus::ManualIntervention;
                rec.last_error_class = Some(ResumeErrorClass::TargetUnverified);
                rec.last_error = Some(
                    "续跑验证期间目标会话已切换或丢失，已停止自动操作，请人工确认".to_string(),
                );
                return Some(ResumeNotification {
                    title: format!("{} 续跑验证中断", rec.client.display_zh()),
                    body: rec.last_error.clone().unwrap_or_default(),
                    is_error: true,
                });
            }
        };

        let after = adapter.inspect_ui_state(&window);
        self.records[idx].last_observed_ui_state = Some(after.summary.clone());

        let before = self
            .verify_baselines
            .get(&rec_id)
            .map(|b| b.before.clone())
            .unwrap_or_else(|| after.clone());

        if let Some(evidence) = verify_generation_started(&before, &after) {
            self.verify_baselines.remove(&rec_id);
            let rec = &mut self.records[idx];
            rec.status = ResumeStatus::Running;
            rec.last_success_event = Some(format!("UIA 确认进入生成状态: {evidence}"));
            rec.last_error = None;
            rec.uia_last_transition_at = Some(now_ts);
            log_info("uia", &format!("VERIFY_GENERATION -> RUNNING: {evidence}"));
            return Some(ResumeNotification {
                title: format!("{} 已确认自动续跑开始生成", rec.client.display_zh()),
                body: evidence,
                is_error: false,
            });
        }

        if elapsed >= timeout_secs {
            self.verify_baselines.remove(&rec_id);
            let rec = &mut self.records[idx];
            rec.status = ResumeStatus::UiaTimeout;
            rec.last_error_class = Some(ResumeErrorClass::UiaTimeout);
            rec.last_error = Some(format!(
                "发送续跑指令 {} 秒后 UIA 未检测到生成中状态（绝不重复发送，请人工确认）",
                timeout_secs as u64
            ));
            rec.uia_last_transition_at = Some(now_ts);
            log_warn("uia", rec.last_error.as_deref().unwrap_or(""));
            return Some(ResumeNotification {
                title: format!("{} 续跑确认超时，请人工检查", rec.client.display_zh()),
                body: rec.last_error.clone().unwrap_or_default(),
                is_error: true,
            });
        }

        None
    }

    /// 9. RUNNING：任务确认运行后，低频识别界面生成结束状态并记录完成事件。
    fn poll_running_completion(&mut self, idx: usize, now_ts: f64) -> Option<ResumeNotification> {
        let last_t = self.records[idx].uia_last_transition_at.unwrap_or(0.0);
        if now_ts - last_t < 8.0 {
            return None;
        }
        self.records[idx].uia_last_transition_at = Some(now_ts);

        let client = self.records[idx].client;
        let adapter = adapter_for(client);
        let spec = TargetSessionSpec::from_pending(&self.records[idx]);
        let Ok(windows) = self.uia.inspect_app_windows(client) else {
            return None;
        };
        let TargetMatchOutcome::Matched { window, .. } =
            adapter.verify_target_session(&windows, &spec)
        else {
            return None;
        };
        let after = adapter.inspect_ui_state(&window);
        self.records[idx].last_observed_ui_state = Some(after.summary.clone());

        if !after.is_generating {
            let rec = &mut self.records[idx];
            if after.quota_notice_detected {
                rec.status = ResumeStatus::ManualIntervention;
                rec.last_error_class = Some(ResumeErrorClass::QuotaExhausted429);
                rec.last_error =
                    Some("续跑期间再次检测到额度限制提示，已暂停等待人工处理".to_string());
                return Some(ResumeNotification {
                    title: format!("{} 再次遇到额度限制", rec.client.display_zh()),
                    body: rec.last_error.clone().unwrap_or_default(),
                    is_error: true,
                });
            }
            rec.status = ResumeStatus::Completed;
            rec.completed_at = Some(now_ts);
            rec.last_success_event = Some("UIA 检测到目标会话生成结束，任务已完成".to_string());
            if let Some(tn) = rec.scheduler_task_name.take() {
                let _ = self.scheduler.delete_task(&tn);
            }
            log_info(
                "uia",
                "RUNNING -> COMPLETED: UIA 检测到生成结束，已记录完成事件",
            );
            return Some(ResumeNotification {
                title: format!("{} 自动续跑任务已完成", rec.client.display_zh()),
                body: "已检测到目标会话生成结束并清理定时唤醒任务。".to_string(),
                is_error: false,
            });
        }
        None
    }
}
