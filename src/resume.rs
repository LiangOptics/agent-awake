//! 原生 Windows UI Automation (UIA) 桌面自动续跑引擎（v0.2.4）。
//!
//! 完整状态机：
//! `WAITING_FOR_RESET -> SYSTEM_RESUME -> WAITING_FOR_DISPLAY -> FINDING_APPLICATION
//!   -> SEARCHING_TARGET_SESSION -> SWITCHING_TARGET_SESSION -> VERIFYING_TARGET_SESSION
//!   -> READY_TO_RESUME -> RESUME_SENT -> VERIFYING_GENERATION -> RUNNING -> COMPLETED`
//!
//! 非终态保护与人工介入状态：
//! `WAITING_FOR_UNLOCK`, `TARGET_NOT_FOUND` (有限本地只读复查), `TARGET_UNVERIFIED` (有限复查),
//! `WAITING_FOR_USER`, `UIA_UNSUPPORTED`, `UIA_TIMEOUT`, `RESUME_FAILED`, `RETRY_WAIT`, `CANCELLED`
//!
//! 严格安全底线：
//! - 彻底移除 `codex exec resume`、`codex exec fork` 与 CLI 无人值守模式；
//! - 绝不强杀 Codex Desktop / Antigravity，绝不删除 writer lock，绝不修改内部数据库；
//! - 绝不绕过 Windows 锁屏或输入密码；锁屏时进入 `WAITING_FOR_UNLOCK`；
//! - 严格拆分应用身份识别、全量窗口枚举、主动会话导航与四态会话核验；
//! - 绝不把顶层窗口标题（如 `ChatGPT`）当作当前会话标题；
//! - 任何关键字段 `MISMATCHED` 或 `AMBIGUOUS` 均硬禁止发送；
//! - 绝不使用固定坐标盲点；全局 UIA 操作互斥防多应用冲突；用户正在操作时延后输入；
//! - 绝不因响应慢而重复点击或重复发送“继续”。

use crate::codex_monitor;
use crate::config::{log_error, log_info, log_warn, pending_resumes_path, AppConfig};
use crate::models::*;
use crate::registry::{QuotaInterruptionEvent, TaskRegistry};
use crate::scheduler::{WakeScheduler, WindowsTaskScheduler};
use crate::system::{redact_secrets, NamedMutexGuard};
use crate::uia::{
    adapter_for, execute_uia_resume_action_with_options, is_synthetic_placeholder_title,
    verify_generation_started, write_uia_audit_report, ActiveSessionCapture, AppIdentityVerdict,
    NavigationOutcome, SessionLockState, SessionVerificationReport, TargetSessionSpec,
    UiSessionInspection, UiaActionResult, UiaBackend, UiaWindowSnapshot, WindowsUiaBackend,
};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// 临时网络错误有限退避序列（秒）：1 分钟 -> 3 分钟 -> 5 分钟，最多 3 次。
pub const NETWORK_BACKOFF_SECS: [u64; 3] = [60, 180, 300];

/// 暂时未找到或暂未确认目标会话时的最大有限本地只读 UIA 复查次数（达到上限转 `WAITING_FOR_USER`）。
pub const MAX_UIA_RECHECKS: u32 = 3;

/// 默认有限复查间隔（秒）。
pub const DEFAULT_UIA_RECHECK_INTERVAL_SECS: f64 = 30.0;

/// 跨进程调度器命名互斥锁名称（防止多个 Windows 计划任务或并发触发同时执行）。
pub const SCHEDULER_MUTEX_NAME: &str = r"Local\AgentAwake_ResumeScheduler_Mutex";

/// 判断目标唤醒时间是否超出自动唤醒安全跨度（默认 > 24 小时，疑似周限额时间）。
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

/// 可注入的只读额度核查提供器（隔离测试时使用 Mock，真实运行时调用只读额度检查）。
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

/// 内存中维护的待验证基线（用于在 `VERIFYING_GENERATION` 阶段 5–30 秒观察期内做 UIA 前后对比）。
#[derive(Clone, Debug)]
struct VerifyBaseline {
    before: UiSessionInspection,
    last_checked_at: f64,
}

/// 统一的三步识别 + 主动寻路 + 四态核验内部返回结果。
#[allow(clippy::large_enum_variant)]
enum LocateAndVerifyResult {
    Verified {
        window: UiaWindowSnapshot,
        report: SessionVerificationReport,
        navigated: bool,
    },
    TargetNotFound {
        reason: String,
        summary: String,
    },
    TargetUnverified {
        reason: String,
        summary: String,
        /// 明确多候选歧义：立即提示人工绑定，避免无效重复搜索。
        force_waiting_user: bool,
    },
    UiaUnsupported {
        reason: String,
    },
}

/// 统一的 Windows UIA 自动续跑管理器（支持多任务独立管理、主动会话导航、四态核验与手动绑定）。
pub struct ResumeManager {
    store_path: PathBuf,
    cli_exe: PathBuf,
    scheduler: Arc<dyn WakeScheduler>,
    uia: Arc<dyn UiaBackend>,
    quota_checker: Arc<dyn QuotaChecker>,
    records: Vec<PendingResume>,
    verify_baselines: HashMap<String, VerifyBaseline>,
    /// 测试隔离时可缩短 `VERIFYING_GENERATION` 最小观察等待（生产默认 5 秒）。
    pub verify_min_wait_secs: f64,
    /// 切换会话后等待页面刷新的毫秒数（生产默认 1200ms，隔离测试可置 0）。
    pub post_switch_wait_ms: u64,
    /// 暂时未找到/未确认时的有限本地只读复查间隔秒数（默认 30 秒，隔离测试可置 0）。
    pub uia_recheck_interval_secs: f64,
    /// 测试隔离时可跳过工作目录存在性检查。
    pub skip_cwd_exists_check: bool,
    /// 隔离测试模式（禁用跨进程全局调度互斥锁，避免与真实守护进程互相阻塞）。
    pub isolate_mutex: bool,
    /// 测试隔离时可禁用从本机 `~/.codex/state_5.sqlite` 自动补全元数据。
    pub disable_live_metadata_enrich: bool,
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
        let mut migrated = false;
        let codex_home = codex_monitor::CodexRolloutMonitor::default_home();

        // 安全兼容迁移旧版待恢复任务：绝不删除旧任务、绝不丢弃 Thread ID，仅补全缺失的真实标题/项目/指纹
        for r in &mut records {
            if r.execution_mode != CodexExecutionMode::DesktopUia {
                r.execution_mode = CodexExecutionMode::DesktopUia;
                migrated = true;
            }
            if r.current_run_is_fork || r.fork_attempted {
                r.current_run_is_fork = false;
                migrated = true;
            }
            if r.last_active_at.is_none() {
                r.last_active_at = Some(r.interrupted_at);
                migrated = true;
            }
            if r.target_session_title.is_none()
                && !r.minimal_context.trim().is_empty()
                && !is_synthetic_placeholder_title(&r.minimal_context)
            {
                r.target_session_title = Some(r.minimal_context.clone());
                migrated = true;
            }
            if r.client.is_codex()
                && (r.status.is_pending() || r.status.is_attention_state())
                && enrich_record_from_codex_store(r, &codex_home)
            {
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
            post_switch_wait_ms: 1200,
            uia_recheck_interval_secs: DEFAULT_UIA_RECHECK_INTERVAL_SECS,
            skip_cwd_exists_check: false,
            isolate_mutex: false,
            disable_live_metadata_enrich: false,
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

    /// 登记一条新的额度耗尽待续跑记录（自动从源头补全真实会话标题、项目名称与脱敏任务消息指纹）。
    pub fn enqueue_quota_event(
        &mut self,
        ev: QuotaInterruptionEvent,
        config: &AppConfig,
        now_ts: f64,
    ) -> Option<ResumeNotification> {
        let base_reset = ev
            .quota_reset_at
            .unwrap_or(now_ts + config.fallback_retry_interval_secs as f64);
        let cycle_anchor = base_reset.floor() as i64;

        let target_folder = folder_from_path(&ev.cwd);
        let mut keywords = Vec::new();
        if target_folder.len() >= 2 {
            keywords.push(target_folder.clone());
        }
        let mut real_title = (!ev.minimal_context.trim().is_empty()
            && !is_synthetic_placeholder_title(&ev.minimal_context))
        .then(|| ev.minimal_context.trim().to_string());
        let mut project_name = (!target_folder.is_empty()).then(|| target_folder.clone());
        let mut fingerprints = Vec::new();

        // 源头补全：对于 Codex 会话，从 `~/.codex/state_5.sqlite` + `.codex-global-state.json` 读取真实标题、项目与消息指纹
        if ev.client.is_codex() && !self.disable_live_metadata_enrich {
            let codex_home = codex_monitor::CodexRolloutMonitor::default_home();
            if let Some(meta) = codex_monitor::read_thread_meta(&codex_home, &ev.session_id) {
                if let Some(t) = meta.best_session_title() {
                    real_title = Some(t);
                }
                if let Some(p) = meta.project_name.filter(|s| !s.trim().is_empty()) {
                    project_name = Some(p);
                }
                fingerprints = meta.message_fingerprints;
            }
        }
        if let Some(ref t) = real_title {
            if !keywords.iter().any(|k| k.eq_ignore_ascii_case(t)) {
                keywords.push(t.clone());
            }
        }
        if let Some(ref p) = project_name {
            if p.len() >= 2 && !keywords.iter().any(|k| k.eq_ignore_ascii_case(p)) {
                keywords.push(p.clone());
            }
        }

        // 只读探测当前已确认的目标应用进程路径（仅作辅助线索，不阻塞 UI）
        let adapter = adapter_for(ev.client);
        let detected_app_info = self
            .uia
            .inspect_app_windows(ev.client)
            .ok()
            .and_then(|wins| {
                wins.into_iter()
                    .find(|w| {
                        matches!(
                            adapter.identify_application(w),
                            AppIdentityVerdict::Confirmed { .. }
                        )
                    })
                    .map(|w| (w.executable_path, w.window_title))
            });

        // 同一 session_id 已有未完成/待关注任务时，刷新重置时间与最新真实标题，绝不重复入队
        if let Some(existing) = self.records.iter_mut().find(|r| {
            r.session_id == ev.session_id
                && (r.status.is_pending() || r.status.is_attention_state())
        }) {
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
                existing.uia_recheck_count = 0;
            }
            let jitter = existing
                .jitter_delay_secs
                .unwrap_or(config.quota_jitter_min_secs);
            existing.quota_reset_at = ev.quota_reset_at;
            existing.next_attempt_at =
                base_reset + config.reset_safety_buffer_secs as f64 + jitter as f64;
            existing.reason = ev.reason;
            existing.last_active_at = Some(ev.interrupted_at);
            if !existing.manual_binding_confirmed {
                if let Some(ref t) = real_title {
                    existing.target_session_title = Some(t.clone());
                    existing.minimal_context = t.clone();
                }
            }
            if let Some(ref p) = project_name {
                existing.target_project_name = Some(p.clone());
            }
            for fp in fingerprints {
                if !existing
                    .target_message_fingerprints
                    .iter()
                    .any(|x| x.eq_ignore_ascii_case(&fp))
                {
                    existing.target_message_fingerprints.push(fp);
                }
            }
            for kw in keywords {
                if !existing
                    .target_keywords
                    .iter()
                    .any(|x| x.eq_ignore_ascii_case(&kw))
                {
                    existing.target_keywords.push(kw);
                }
            }
            if let Some((path, title)) = detected_app_info {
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
        let display_ctx = real_title
            .clone()
            .unwrap_or_else(|| ev.minimal_context.clone());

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
            minimal_context: display_ctx,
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
            target_app_path: detected_app_info
                .as_ref()
                .map(|(p, _)| p.clone())
                .filter(|s| !s.is_empty()),
            target_window_title: detected_app_info
                .as_ref()
                .map(|(_, t)| t.clone())
                .filter(|s| !s.is_empty()),
            target_session_title: real_title,
            target_task_fingerprint: (!target_folder.is_empty()).then_some(target_folder),
            target_keywords: keywords,
            last_observed_ui_state: None,
            uia_action_dispatched: false,
            uia_dispatched_at: None,
            uia_last_transition_at: Some(now_ts),
            target_project_name: project_name,
            target_message_fingerprints: fingerprints,
            last_active_at: Some(ev.interrupted_at),
            uia_recheck_count: 0,
            manual_binding_confirmed: false,
            bound_session_title: None,
            last_verification_summary: None,
        };

        log_info(
            "resume",
            &format!(
                "已登记 Desktop UIA 待续跑任务 [{}] 会话={} 标题=`{}` 项目=`{}` 预计恢复={} (Jitter={}s)",
                rec.client.display_zh(),
                short_id(&rec.session_id),
                rec.target_session_title.as_deref().unwrap_or(&rec.minimal_context),
                rec.target_project_name.as_deref().unwrap_or("未知"),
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
            body: format!(
                "预计 {eta_str}（含防并发 Jitter）通过 Windows UIA 自动定位并续跑原会话。"
            ),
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
                ResumeStatus::WaitingReset
                    | ResumeStatus::RetryWait
                    | ResumeStatus::TargetNotFound
                    | ResumeStatus::TargetUnverified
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
                        short_id(&rec.session_id),
                        settle as u64
                    ),
                );
            }
        }
        if changed {
            self.persist();
        }
    }

    /// 手动新建自动唤醒与恢复任务（精确按用户设定时间启动，不叠加随机 Jitter，允许提前最多 7 天）。
    pub fn create_manual_resume(
        &mut self,
        draft: ManualResumeDraft,
        config: &AppConfig,
        now_ts: f64,
    ) -> Result<(PendingResume, ResumeNotification), String> {
        let title = draft.session_title.trim();
        if title.is_empty() {
            return Err("目标会话标题不能为空。".to_string());
        }
        if is_synthetic_placeholder_title(title) {
            return Err(
                "请填写具体的目标会话标题（不能使用通用占位名如 ChatGPT / Codex）。".to_string(),
            );
        }
        if !draft.scheduled_at.is_finite() || draft.scheduled_at <= now_ts + 5.0 {
            return Err("启动时间必须晚于当前时间（至少 5 秒后）。".to_string());
        }
        if draft.scheduled_at > now_ts + 7.0 * 86_400.0 {
            return Err("启动时间超出上限：最多支持提前 7 天创建定时唤醒任务。".to_string());
        }

        let session_id = draft
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("manual-{}", &new_id()[..12]));
        let project_name = draft
            .project_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let cwd = draft
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_default();

        let mut keywords = vec![title.to_string()];
        if let Some(ref proj) = project_name {
            if proj.len() >= 2 && !keywords.iter().any(|k| k.eq_ignore_ascii_case(proj)) {
                keywords.push(proj.clone());
            }
        }

        let scheduled_str = format_local_time(draft.scheduled_at);
        let id = new_id();
        let rec = PendingResume {
            id: id.clone(),
            client: draft.client,
            execution_mode: CodexExecutionMode::DesktopUia,
            session_id: session_id.clone(),
            task_id: format!("manual-{id}"),
            cwd,
            interrupted_at: now_ts,
            reason: format!("用户手动定时唤醒与恢复（计划时间：{scheduled_str}）"),
            quota_reset_at: Some(draft.scheduled_at),
            reset_time_source: ResetTimeSource::UserScheduled,
            quota_window_kind: QuotaWindowKind::Other,
            minimal_context: title.to_string(),
            sandbox_policy: None,
            approval_mode: None,
            model: None,
            codex_cli_version: None,
            retry_count: 0,
            max_retries: config.max_resume_retries.max(1),
            network_retry_count: 0,
            jitter_delay_secs: Some(0),
            jitter_cycle_anchor: Some(draft.scheduled_at.floor() as i64),
            wake_stabilize_until: None,
            next_attempt_at: draft.scheduled_at,
            status: ResumeStatus::WaitingReset,
            can_auto_resume: true,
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
            target_app_path: draft
                .app_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
            target_window_title: draft
                .window_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
            target_session_title: Some(title.to_string()),
            target_task_fingerprint: project_name.clone(),
            target_keywords: keywords,
            last_observed_ui_state: None,
            uia_action_dispatched: false,
            uia_dispatched_at: None,
            uia_last_transition_at: Some(now_ts),
            target_project_name: project_name,
            target_message_fingerprints: draft.message_fingerprints,
            last_active_at: Some(now_ts),
            uia_recheck_count: 0,
            manual_binding_confirmed: true,
            bound_session_title: Some(title.to_string()),
            last_verification_summary: None,
        };

        self.records.push(rec);
        self.persist();
        self.sync_schedules_for_mode(config, now_ts);

        let created = self
            .records
            .iter()
            .find(|r| r.id == id)
            .cloned()
            .ok_or_else(|| "创建任务后读取记录失败".to_string())?;

        let sched_note = if !config.auto_resume_enabled {
            "（提醒：当前「自动续跑」总开关已关闭，请开启后再等待触发）".to_string()
        } else if config.quota_wait_mode == QuotaWaitMode::EnergySaving {
            if let Some(tn) = &created.scheduler_task_name {
                format!("（已创建 Windows 定时唤醒计划任务：{tn}）")
            } else {
                "（未能创建 Windows WakeToRun 计划任务，请检查系统权限或切换保持唤醒模式）"
                    .to_string()
            }
        } else {
            "（当前处于保持唤醒模式，到点将直接执行 UIA 恢复）".to_string()
        };

        log_info(
            "resume",
            &format!(
                "已手动新建定时唤醒与恢复任务 [{}] id={} 标题=`{title}` 计划时间={scheduled_str} {sched_note}",
                created.client.display_zh(),
                created.id
            ),
        );

        let note = ResumeNotification {
            title: format!("已新建 {} 定时唤醒与恢复任务", created.client.display_zh()),
            body: format!("将在 {scheduled_str} 启动并尝试向「{title}」发送继续。{sched_note}"),
            is_error: false,
        };
        Ok((created, note))
    }

    /// 根据当前睡眠策略与 `auto_resume_enabled` 同步 Windows Task Scheduler (`WakeToRun`) 唤醒任务。
    pub fn sync_schedules_for_mode(&mut self, config: &AppConfig, now_ts: f64) {
        let mut changed = false;
        for rec in &mut self.records {
            let within_horizon = if rec.reset_time_source == ResetTimeSource::UserScheduled {
                rec.next_attempt_at <= now_ts + 7.0 * 86_400.0
            } else {
                !exceeds_auto_wake_horizon(rec.next_attempt_at, now_ts, config)
            };
            let needs_wake_task = config.auto_resume_enabled
                && config.quota_wait_mode == QuotaWaitMode::EnergySaving
                && rec.can_auto_resume
                && matches!(
                    rec.status,
                    ResumeStatus::WaitingReset | ResumeStatus::RetryWait
                )
                && rec.next_attempt_at > now_ts
                && within_horizon;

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
            log_info("resume", &format!("用户已取消全部 {count} 个待恢复任务"));
            self.persist();
        }
        count
    }

    /// 取消单个指定的待恢复任务，绝不影响其他待恢复任务。
    pub fn cancel_one(&mut self, task_id: &str) -> bool {
        let Some(rec) = self
            .records
            .iter_mut()
            .find(|r| r.id == task_id || r.session_id == task_id)
        else {
            return false;
        };
        if !rec.status.is_pending() && !rec.status.is_attention_state() {
            return false;
        }
        let rid = rec.id.clone();
        let sid = short_id(&rec.session_id).to_string();
        rec.status = ResumeStatus::Canceled;
        if let Some(tn) = rec.scheduler_task_name.take() {
            let _ = self.scheduler.delete_task(&tn);
        }
        self.verify_baselines.remove(&rid);
        log_info(
            "resume",
            &format!("用户已单独取消待恢复任务 id={rid} (session={sid})"),
        );
        self.persist();
        true
    }

    /// 手动对单个或全部待恢复任务触发「立即尝试恢复」：
    /// 严格遵守：不得绕过额度恢复检查、不得绕过会话身份核验、不得绕过防重复发送护栏。
    pub fn request_retry_now(&mut self, target_id: Option<&str>, now_ts: f64) -> usize {
        let mut count = 0;
        for rec in &mut self.records {
            if let Some(tid) = target_id {
                if rec.id != tid && rec.session_id != tid {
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
            if !retryable {
                continue;
            }
            // 防重复发送硬护栏：同一恢复周期内已经发送过续跑指令且尚未完成，禁止强行重发
            if rec.uia_action_dispatched && rec.status == ResumeStatus::VerifyingGeneration {
                log_warn(
                    "resume",
                    &format!(
                        "任务 {} 正在等待生成确认，禁止重复发送续跑指令",
                        short_id(&rec.session_id)
                    ),
                );
                continue;
            }
            // 保留额度检查入口：重新从 WaitingReset(now_ts) 进入，由 process_due 统一做额度检查 -> 应用识别 -> 主动寻路 -> 四态核验
            rec.status = ResumeStatus::WaitingReset;
            rec.next_attempt_at = now_ts;
            rec.wake_stabilize_until = None;
            rec.manual_retry_requested = true;
            rec.uia_recheck_count = 0;
            rec.uia_action_dispatched = false;
            rec.uia_dispatched_at = None;
            rec.uia_last_transition_at = Some(now_ts);
            self.verify_baselines.remove(&rec.id);
            count += 1;
        }
        if count > 0 {
            log_info(
                "resume",
                &format!("用户手动触发 {count} 个待恢复任务执行安全核验与 UIA 续跑（不绕过额度与身份核验）"),
            );
            self.persist();
        }
        count
    }

    /// 单个任务「定位目标会话」：通过原生 UIA 查找并切换到该会话并输出四态核验结论，但**绝不发送任何续跑内容**。
    pub fn locate_target_session(
        &mut self,
        target_id: &str,
        now_ts: f64,
    ) -> Result<String, String> {
        let Some(idx) = self
            .records
            .iter()
            .position(|r| r.id == target_id || r.session_id == target_id)
        else {
            return Err("未找到指定的待恢复任务".to_string());
        };

        // 定位操作同样遵守全局 UIA 互斥锁，避免与后台续跑冲突
        let _op_guard = self.uia.try_acquire_operation_guard()?;

        if let SessionLockState::Locked { reason } | SessionLockState::Unknown { reason } =
            self.uia.check_session_unlocked()
        {
            return Err(format!("桌面尚未解锁，无法定位会话: {reason}"));
        }

        if !self.disable_live_metadata_enrich && self.records[idx].client.is_codex() {
            let codex_home = codex_monitor::CodexRolloutMonitor::default_home();
            enrich_record_from_codex_store(&mut self.records[idx], &codex_home);
        }

        let prev_status = self.records[idx].status;
        let res = self.locate_and_verify_target(idx, now_ts, true);
        // 定位操作严禁改变任务原调度状态（例如 WaitingReset），避免跳过后续额度检查
        self.records[idx].status = prev_status;
        let msg = match res {
            LocateAndVerifyResult::Verified {
                window,
                report,
                navigated,
            } => {
                let summary = report.summary_line();
                self.records[idx].last_verification_summary = Some(summary.clone());
                self.records[idx].target_window_title = Some(window.window_title.clone());
                if !window.executable_path.is_empty() {
                    self.records[idx].target_app_path = Some(window.executable_path.clone());
                }
                self.records[idx].last_error = None;
                self.persist();
                let nav_str = if navigated {
                    "（已自动切换至目标会话）"
                } else {
                    "（当前窗口已打开该目标会话）"
                };
                log_info(
                    "uia",
                    &format!("[只读定位] 定位目标会话成功{nav_str}: {summary}"),
                );
                format!("已成功定位并核验目标会话{nav_str}\n{summary}")
            }
            LocateAndVerifyResult::TargetNotFound { reason, summary } => {
                self.records[idx].last_verification_summary = Some(summary);
                self.persist();
                return Err(format!("暂未找到目标应用窗口: {reason}"));
            }
            LocateAndVerifyResult::TargetUnverified {
                reason, summary, ..
            } => {
                self.records[idx].last_verification_summary = Some(summary);
                self.persist();
                return Err(format!(
                    "未能唯一确认目标会话（未发送任何内容）: {reason}\n若您已在界面中打开正确会话，可点击「绑定当前会话」。"
                ));
            }
            LocateAndVerifyResult::UiaUnsupported { reason } => {
                return Err(format!("目标应用未暴露完整 UIA 控件树: {reason}"));
            }
        };
        Ok(msg)
    }

    /// 只读读取目标应用当前活动窗口所展示的会话信息（供“绑定当前会话”弹窗二次确认使用）。
    pub fn inspect_current_session(
        &self,
        client: ResumeClientKind,
    ) -> Result<ActiveSessionCapture, String> {
        if let SessionLockState::Locked { reason } | SessionLockState::Unknown { reason } =
            self.uia.check_session_unlocked()
        {
            return Err(format!("桌面尚未解锁，无法读取当前会话: {reason}"));
        }
        let adapter = adapter_for(client);
        let windows = self.uia.inspect_app_windows(client)?;
        let confirmed: Vec<&UiaWindowSnapshot> = windows
            .iter()
            .filter(|w| {
                matches!(
                    adapter.identify_application(w),
                    AppIdentityVerdict::Confirmed { .. }
                )
            })
            .collect();
        if confirmed.is_empty() {
            return Err(format!(
                "未找到已确认身份的 {} 窗口（已检查 {} 个候选窗口）",
                adapter.app_name(),
                windows.len()
            ));
        }
        let chosen = confirmed
            .iter()
            .find(|w| w.accessibility_tree_exposed)
            .copied()
            .unwrap_or(confirmed[0]);
        Ok(adapter.capture_active_session(chosen))
    }

    /// 用户在确认弹窗明确同意后，将指定待恢复任务绑定至当前打开的会话并立即重新核验。
    pub fn bind_current_session(&mut self, target_id: &str, now_ts: f64) -> Result<String, String> {
        let Some(idx) = self
            .records
            .iter()
            .position(|r| r.id == target_id || r.session_id == target_id)
        else {
            return Err("未找到指定的待恢复任务".to_string());
        };
        let _op_guard = self.uia.try_acquire_operation_guard()?;
        let client = self.records[idx].client;
        let capture = self.inspect_current_session(client)?;

        let captured_title = capture
            .current_session_title
            .clone()
            .filter(|t| !t.trim().is_empty() && !is_synthetic_placeholder_title(t))
            .ok_or_else(|| {
                "未能从当前界面读取到有效的会话标题（请确保已在目标应用内打开具体对话会话后再绑定）"
                    .to_string()
            })?;

        {
            let rec = &mut self.records[idx];
            rec.bound_session_title = Some(captured_title.clone());
            rec.target_session_title = Some(captured_title.clone());
            rec.minimal_context = captured_title.clone();
            rec.manual_binding_confirmed = true;
            if let Some(proj) = &capture.project_hint {
                if !proj.trim().is_empty() {
                    rec.target_project_name = Some(proj.clone());
                }
            }
            if !capture.executable_path.is_empty() {
                rec.target_app_path = Some(capture.executable_path.clone());
            }
            if !capture.window_title.is_empty() {
                rec.target_window_title = Some(capture.window_title.clone());
            }
            for fp in &capture.message_fingerprints {
                if !rec
                    .target_message_fingerprints
                    .iter()
                    .any(|x| x.eq_ignore_ascii_case(fp))
                {
                    rec.target_message_fingerprints.push(fp.clone());
                }
            }
            if !rec
                .target_keywords
                .iter()
                .any(|x| x.eq_ignore_ascii_case(&captured_title))
            {
                rec.target_keywords.push(captured_title.clone());
            }
            rec.uia_recheck_count = 0;
            rec.last_error = None;
            rec.last_error_class = None;
            rec.uia_last_transition_at = Some(now_ts);
        }

        // 绑定后立即重新执行只读四态核验，确保新绑定信息可以稳定匹配
        let verify = self.locate_and_verify_target(idx, now_ts, false);
        let summary = match verify {
            LocateAndVerifyResult::Verified { report, .. } => report.summary_line(),
            LocateAndVerifyResult::TargetUnverified {
                reason, summary, ..
            } => {
                self.records[idx].last_verification_summary = Some(summary);
                self.persist();
                return Err(format!("已记录绑定标题，但即时复核仍未通过: {reason}"));
            }
            LocateAndVerifyResult::TargetNotFound { reason, summary } => {
                self.records[idx].last_verification_summary = Some(summary);
                self.persist();
                return Err(format!("已记录绑定标题，但窗口暂时不可见: {reason}"));
            }
            LocateAndVerifyResult::UiaUnsupported { reason } => {
                self.persist();
                return Err(format!("当前窗口 UIA 控件树不可用: {reason}"));
            }
        };

        let rec = &mut self.records[idx];
        rec.last_verification_summary = Some(summary.clone());
        // 若额度尚未重置，保持等待额度恢复；若已过重置时间，重新进入可自动续跑队列（绝不绕过额度限制）
        let quota_still_waiting = rec.quota_reset_at.is_some_and(|r| now_ts < r);
        if quota_still_waiting {
            rec.status = ResumeStatus::WaitingReset;
        } else {
            rec.status = ResumeStatus::WaitingReset;
            rec.next_attempt_at = now_ts;
            rec.uia_action_dispatched = false;
            rec.uia_dispatched_at = None;
        }
        let sid = short_id(&rec.session_id).to_string();
        log_info(
            "resume",
            &format!(
                "用户已手动绑定当前会话: session={sid} -> 绑定标题=`{captured_title}` | 复核通过: {summary}"
            ),
        );
        self.persist();
        Ok(format!(
            "已绑定当前会话「{captured_title}」并通过身份核验，任务已重新进入自动续跑队列。\n{summary}"
        ))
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
                    let check = self
                        .quota_checker
                        .check_quota(&self.records[idx], config, now_ts);
                    match check {
                        QuotaCheckOutcome::CircuitBreak {
                            error_class,
                            reason,
                        } => {
                            let rec = &mut self.records[idx];
                            rec.status = ResumeStatus::WaitingForUser;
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
                            rec.manual_retry_requested = false;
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
                                rec.status = ResumeStatus::WaitingForUser;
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

                    let is_manual = self.records[idx].manual_retry_requested;
                    self.records[idx].manual_retry_requested = false;
                    self.records[idx].status = ResumeStatus::WaitingForDisplay;
                    self.records[idx].uia_last_transition_at = Some(now_ts);
                    log_info(
                        "resume",
                        &format!(
                            "状态流转 [{}]: WAITING_FOR_RESET -> WAITING_FOR_DISPLAY (session={})",
                            self.records[idx].client.display_zh(),
                            short_id(&self.records[idx].session_id)
                        ),
                    );
                    changed = true;
                    if let Some(n) =
                        self.advance_uia_pipeline(idx, now_ts, config, registry, is_manual)
                    {
                        notes.push(n);
                    }
                }
                ResumeStatus::SystemResume => {
                    let until = self.records[idx].wake_stabilize_until.unwrap_or(now_ts);
                    if now_ts < until {
                        continue;
                    }
                    let is_manual = self.records[idx].manual_retry_requested;
                    self.records[idx].manual_retry_requested = false;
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
                    if let Some(n) =
                        self.advance_uia_pipeline(idx, now_ts, config, registry, is_manual)
                    {
                        notes.push(n);
                    }
                }
                ResumeStatus::WaitingForUnlock => {
                    let last_t = self.records[idx].uia_last_transition_at.unwrap_or(0.0);
                    if now_ts - last_t < 10.0 && !self.records[idx].manual_retry_requested {
                        continue;
                    }
                    let is_manual = self.records[idx].manual_retry_requested;
                    self.records[idx].manual_retry_requested = false;
                    self.records[idx].uia_last_transition_at = Some(now_ts);
                    if let SessionLockState::Unlocked { desktop_name } =
                        self.uia.check_session_unlocked()
                    {
                        log_info(
                            "resume",
                            &format!(
                                "检测到桌面已解锁 ({desktop_name}): WAITING_FOR_UNLOCK -> WAITING_FOR_DISPLAY"
                            ),
                        );
                        self.records[idx].status = ResumeStatus::WaitingForDisplay;
                        self.records[idx].last_error = None;
                        changed = true;
                        if let Some(n) =
                            self.advance_uia_pipeline(idx, now_ts, config, registry, is_manual)
                        {
                            notes.push(n);
                        }
                    }
                }
                ResumeStatus::TargetNotFound | ResumeStatus::TargetUnverified => {
                    // 非终态有限本地只读复查：保留原任务与 Thread ID，达到上限才转 WAITING_FOR_USER
                    if now_ts < self.records[idx].next_attempt_at
                        && !self.records[idx].manual_retry_requested
                    {
                        continue;
                    }
                    let is_manual = self.records[idx].manual_retry_requested;
                    self.records[idx].manual_retry_requested = false;
                    if self.records[idx].uia_recheck_count >= MAX_UIA_RECHECKS {
                        let rec = &mut self.records[idx];
                        rec.status = ResumeStatus::WaitingForUser;
                        rec.uia_last_transition_at = Some(now_ts);
                        let summary = rec
                            .last_verification_summary
                            .as_deref()
                            .unwrap_or("请打开目标会话后点击「绑定当前会话」");
                        rec.last_error = Some(format!(
                            "已连续完成 {MAX_UIA_RECHECKS} 次本地只读 UIA 复查仍未确认目标会话，已转入 WAITING_FOR_USER（原任务与 Thread ID 已保留；请在“管理任务”中使用「定位目标会话」或「绑定当前会话」）。详情: {summary}"
                        ));
                        log_warn("uia", rec.last_error.as_deref().unwrap_or(""));
                        notes.push(ResumeNotification {
                            title: format!("{} 等待用户确认或绑定目标会话", rec.client.display_zh()),
                            body: "已完成有限复查，原待恢复任务已保留；请打开目标会话后点击「绑定当前会话」。".to_string(),
                            is_error: true,
                        });
                        changed = true;
                        continue;
                    }
                    log_info(
                        "uia",
                        &format!(
                            "开始第 {}/{} 次本地只读 UIA 复查 [{}] session={}",
                            self.records[idx].uia_recheck_count + 1,
                            MAX_UIA_RECHECKS,
                            self.records[idx].client.display_zh(),
                            short_id(&self.records[idx].session_id)
                        ),
                    );
                    changed = true;
                    if let Some(n) =
                        self.advance_uia_pipeline(idx, now_ts, config, registry, is_manual)
                    {
                        notes.push(n);
                    }
                }
                ResumeStatus::WaitingForDisplay
                | ResumeStatus::FindingApplication
                | ResumeStatus::SearchingTargetSession
                | ResumeStatus::SwitchingTargetSession
                | ResumeStatus::VerifyingTargetSession
                | ResumeStatus::ReadyToResume
                | ResumeStatus::ResumeSent => {
                    if now_ts < self.records[idx].next_attempt_at
                        && !self.records[idx].manual_retry_requested
                    {
                        continue;
                    }
                    let is_manual = self.records[idx].manual_retry_requested;
                    self.records[idx].manual_retry_requested = false;
                    changed = true;
                    if let Some(n) =
                        self.advance_uia_pipeline(idx, now_ts, config, registry, is_manual)
                    {
                        notes.push(n);
                    }
                }
                ResumeStatus::VerifyingGeneration => {
                    if let Some(n) = self.poll_verify_generation(idx, now_ts, config) {
                        notes.push(n);
                        changed = true;
                    } else if self.records[idx].status != ResumeStatus::VerifyingGeneration {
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

    /// 执行完整的三步 UIA 续跑流水线（受全局 UIA 操作互斥锁保护，绝不与另一应用并发抢焦点）。
    fn advance_uia_pipeline(
        &mut self,
        idx: usize,
        now_ts: f64,
        _config: &AppConfig,
        registry: &mut TaskRegistry,
        is_manual_retry: bool,
    ) -> Option<ResumeNotification> {
        // 全局 UIA 操作互斥锁：Codex 与 Antigravity 绝不并发抢占窗口焦点/剪贴板/输入
        let _op_guard = match self.uia.try_acquire_operation_guard() {
            Ok(g) => g,
            Err(busy_reason) => {
                log_info(
                    "uia",
                    &format!(
                        "全局 UIA 操作互斥中，延后本轮推进 [{}] session={}: {busy_reason}",
                        self.records[idx].client.display_zh(),
                        short_id(&self.records[idx].session_id)
                    ),
                );
                self.records[idx].next_attempt_at = now_ts + 3.0;
                return None;
            }
        };

        // 源头元数据刷新（若用户未手动绑定，则从本地 Codex SQLite 刷新最新真实标题/项目/消息指纹）
        if !self.disable_live_metadata_enrich && self.records[idx].client.is_codex() {
            let codex_home = codex_monitor::CodexRolloutMonitor::default_home();
            enrich_record_from_codex_store(&mut self.records[idx], &codex_home);
        }

        let client = self.records[idx].client;
        let adapter = adapter_for(client);

        // 1. WAITING_FOR_DISPLAY：临时申请 DisplayRequired（不绕过锁屏，结束后立即释放）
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

        // 2. 锁屏保护：严禁操作锁屏界面
        match self.uia.check_session_unlocked() {
            SessionLockState::Unlocked { desktop_name } => {
                log_info(
                    "uia",
                    &format!(
                        "桌面已解锁 ({desktop_name})，开始定位 {} 目标应用窗口 (session={})",
                        adapter.app_name(),
                        short_id(&self.records[idx].session_id)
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

        // 3. FINDING_APPLICATION + SEARCHING_TARGET_SESSION + SWITCHING_TARGET_SESSION + VERIFYING_TARGET_SESSION
        let target_window = match self.locate_and_verify_target(idx, now_ts, true) {
            LocateAndVerifyResult::Verified {
                window,
                report,
                navigated,
            } => {
                let summary = report.summary_line();
                self.records[idx].last_verification_summary = Some(summary.clone());
                self.records[idx].target_window_title = Some(window.window_title.clone());
                if !window.executable_path.is_empty() {
                    self.records[idx].target_app_path = Some(window.executable_path.clone());
                }
                self.records[idx].uia_recheck_count = 0;
                log_info(
                    "uia",
                    &format!("目标会话四态核验通过 (主动切换={navigated}): {summary}"),
                );
                window
            }
            LocateAndVerifyResult::TargetNotFound { reason, summary } => {
                return self.handle_recheckable_failure(
                    idx,
                    now_ts,
                    ResumeStatus::TargetNotFound,
                    ResumeErrorClass::ThreadNotFound,
                    reason,
                    summary,
                    false,
                );
            }
            LocateAndVerifyResult::TargetUnverified {
                reason,
                summary,
                force_waiting_user,
            } => {
                return self.handle_recheckable_failure(
                    idx,
                    now_ts,
                    ResumeStatus::TargetUnverified,
                    ResumeErrorClass::TargetUnverified,
                    reason,
                    summary,
                    force_waiting_user,
                );
            }
            LocateAndVerifyResult::UiaUnsupported { reason } => {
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

        // 4. READY_TO_RESUME：读取已核验窗口的 UI 控件状态
        self.records[idx].status = ResumeStatus::ReadyToResume;
        self.records[idx].uia_last_transition_at = Some(now_ts);
        let inspection = adapter.inspect_ui_state(&target_window);
        self.records[idx].last_observed_ui_state = Some(inspection.summary.clone());
        log_info(
            "uia",
            &format!(
                "进入 READY_TO_RESUME | 界面状态: {}",
                redact_secrets(&inspection.summary)
            ),
        );

        // 若目标会话已正在生成中，说明应用或用户已自行继续，直接跳过绝不重复发送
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
                "目标会话当前已处于生成状态，标记 ALREADY_RESUMED_BY_CLIENT（不发送）",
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
                "检测到本周期已发送过 UIA 续跑指令，严禁重复发送，转入 WAITING_FOR_USER",
            );
            self.records[idx].status = ResumeStatus::WaitingForUser;
            self.records[idx].last_error =
                Some("本周期已执行过一次 UIA 续跑动作，为防止重复发送已停止自动重试".to_string());
            return None;
        }

        // 5. 执行单次 UIA 续跑动作（优先 Continue/Retry Invoke，其次受保护空输入框提交；尊重用户操作防干扰）
        match execute_uia_resume_action_with_options(
            self.uia.as_ref(),
            &target_window,
            &inspection,
            is_manual_retry,
        ) {
            UiaActionResult::DeferredUserActive { reason } => {
                // 用户正在交互：不记失败、不增重试计数、不抢占焦点，5 秒后重新检查
                let rec = &mut self.records[idx];
                rec.status = ResumeStatus::ReadyToResume;
                rec.next_attempt_at = now_ts + 5.0;
                rec.uia_last_transition_at = Some(now_ts);
                log_info(
                    "uia",
                    &format!("用户正在操作桌面，延后执行自动输入: {reason}"),
                );
                None
            }
            UiaActionResult::InvokedButton {
                button_name,
                method,
            } => {
                let rec = &mut self.records[idx];
                rec.retry_count += 1;
                rec.uia_action_dispatched = true;
                rec.uia_dispatched_at = Some(now_ts);
                rec.status = ResumeStatus::ResumeSent;
                log_info(
                    "uia",
                    &format!(
                        "进入 RESUME_SENT: 已通过 {method} 点击按钮 `{button_name}` -> 转入 VERIFYING_GENERATION（等待 5–30s 确认生成态）"
                    ),
                );
                rec.status = ResumeStatus::VerifyingGeneration;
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
                None
            }
            UiaActionResult::SubmittedInput { method, text } => {
                let rec = &mut self.records[idx];
                rec.retry_count += 1;
                rec.uia_action_dispatched = true;
                rec.uia_dispatched_at = Some(now_ts);
                rec.status = ResumeStatus::ResumeSent;
                log_info(
                    "uia",
                    &format!(
                        "进入 RESUME_SENT: 已通过 {method} 发送 `{text}` -> 转入 VERIFYING_GENERATION（等待 5–30s 确认生成态）"
                    ),
                );
                rec.status = ResumeStatus::VerifyingGeneration;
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
                None
            }
            UiaActionResult::Aborted {
                reason,
                needs_manual,
            } => {
                let rec = &mut self.records[idx];
                rec.status = if needs_manual {
                    ResumeStatus::WaitingForUser
                } else {
                    ResumeStatus::AlreadyResumedByClient
                };
                rec.last_error = Some(reason.clone());
                rec.uia_last_transition_at = Some(now_ts);
                log_warn("uia", &format!("中止自动输入（未发送任何内容）: {reason}"));
                Some(ResumeNotification {
                    title: format!("{} 自动续跑已中止，请人工继续", rec.client.display_zh()),
                    body: reason,
                    is_error: needs_manual,
                })
            }
            UiaActionResult::Failed { reason } => {
                let rec = &mut self.records[idx];
                rec.retry_count += 1;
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

    /// 严格分离的三步查找、主动导航与四态核验核心实现（绝不发送任何续跑消息）。
    fn locate_and_verify_target(
        &mut self,
        idx: usize,
        now_ts: f64,
        allow_navigation: bool,
    ) -> LocateAndVerifyResult {
        let client = self.records[idx].client;
        let adapter = adapter_for(client);
        let spec = TargetSessionSpec::from_pending(&self.records[idx]);

        // 步骤 1 & 2：FINDING_APPLICATION —— 枚举全部候选窗口，逐个执行独立应用身份判定
        self.records[idx].status = ResumeStatus::FindingApplication;
        self.records[idx].uia_last_transition_at = Some(now_ts);

        let mut windows = match self.uia.inspect_app_windows(client) {
            Ok(w) => w,
            Err(err) => {
                return LocateAndVerifyResult::UiaUnsupported {
                    reason: format!("Windows UIA 窗口枚举失败: {err}"),
                };
            }
        };

        log_info(
            "uia",
            &format!(
                "[应用定位] {} 候选顶层窗口数={} (目标会话=`{}` 项目=`{}` ThreadID={})",
                adapter.app_name(),
                windows.len(),
                spec.effective_real_title().unwrap_or("无真实标题"),
                spec.project_name.as_deref().unwrap_or("未知"),
                spec.thread_id.as_deref().map(short_id).unwrap_or("无")
            ),
        );

        let mut confirmed_indices = Vec::new();
        let mut rejected_notes = Vec::new();
        for (i, w) in windows.iter().enumerate() {
            match adapter.identify_application(w) {
                AppIdentityVerdict::Confirmed { evidence } => {
                    log_info(
                        "uia",
                        &format!(
                            "  候选窗口[{i}] HWND=0x{:X} PID={} Proc=`{}` Pkg={:?} Title=`{}` 最小化={} UIA树暴露={} 节点={} => CONFIRMED ({})",
                            w.hwnd,
                            w.process_id,
                            w.process_name,
                            w.package_family_name,
                            w.window_title,
                            w.is_minimized,
                            w.accessibility_tree_exposed,
                            w.nodes.len(),
                            evidence
                        ),
                    );
                    confirmed_indices.push(i);
                }
                AppIdentityVerdict::Rejected { reason } => {
                    log_info(
                        "uia",
                        &format!(
                            "  候选窗口[{i}] HWND=0x{:X} PID={} Proc=`{}` Pkg={:?} Title=`{}` => REJECTED ({})",
                            w.hwnd,
                            w.process_id,
                            w.process_name,
                            w.package_family_name,
                            w.window_title,
                            reason
                        ),
                    );
                    rejected_notes.push(format!("0x{:X}(`{}`): {reason}", w.hwnd, w.window_title));
                }
            }
        }

        if confirmed_indices.is_empty() {
            let reason = if windows.is_empty() {
                format!("当前未检测到正在运行的 {} 顶层窗口", adapter.app_name())
            } else {
                format!(
                    "已枚举 {} 个候选窗口，但均未通过 {} 应用身份核验（{}）",
                    windows.len(),
                    adapter.app_name(),
                    rejected_notes.join("；")
                )
            };
            return LocateAndVerifyResult::TargetNotFound {
                summary: reason.clone(),
                reason,
            };
        }

        // 仅当存在真正处于最小化状态的已确认主窗口时，才先通过 UIA WindowPattern / ShowWindow 恢复再重新读取一次
        let needs_restore = confirmed_indices.iter().any(|&i| windows[i].is_minimized);
        if needs_restore && allow_navigation {
            let mut restored_any = false;
            for &i in &confirmed_indices {
                if windows[i].is_minimized {
                    log_info(
                        "uia",
                        &format!(
                            "检测到已确认窗口 HWND=0x{:X} 处于最小化状态，尝试恢复窗口可见性后重新读取 UIA 树",
                            windows[i].hwnd
                        ),
                    );
                    if self.uia.ensure_window_accessible(windows[i].hwnd).is_ok() {
                        restored_any = true;
                    }
                }
            }
            if restored_any {
                if self.post_switch_wait_ms > 0 {
                    std::thread::sleep(Duration::from_millis(self.post_switch_wait_ms.min(600)));
                }
                if let Ok(refreshed) = self.uia.inspect_app_windows(client) {
                    windows = refreshed;
                    confirmed_indices = windows
                        .iter()
                        .enumerate()
                        .filter(|(_, w)| {
                            matches!(
                                adapter.identify_application(w),
                                AppIdentityVerdict::Confirmed { .. }
                            )
                        })
                        .map(|(i, _)| i)
                        .collect();
                }
            }
        }

        let exposed_windows: Vec<UiaWindowSnapshot> = confirmed_indices
            .iter()
            .filter_map(|&i| windows.get(i))
            .filter(|w| w.accessibility_tree_exposed)
            .cloned()
            .collect();

        if exposed_windows.is_empty() {
            return LocateAndVerifyResult::UiaUnsupported {
                reason: format!(
                    "已定位 {} 个 {} 窗口，但均未向 Windows UIA 暴露可读内容控件树（请确认桌面窗口未隐藏且支持无障碍树）",
                    confirmed_indices.len(),
                    adapter.app_name()
                ),
            };
        }

        // 步骤 3：VERIFYING_TARGET_SESSION —— 对全部已确认窗口逐一执行四态核验（绝不在第一个窗口失败就停！）
        self.records[idx].status = ResumeStatus::VerifyingTargetSession;
        self.records[idx].uia_last_transition_at = Some(now_ts);

        let mut verified_matches: Vec<(UiaWindowSnapshot, SessionVerificationReport)> = Vec::new();
        let mut diag_lines: Vec<String> = Vec::new();

        for win in &exposed_windows {
            let report = adapter.verify_active_session(win, &spec);
            let line = redact_secrets(&report.summary_line());
            log_info("uia", &format!("[四态核验] {line}"));
            diag_lines.push(line);
            if report.is_verified() {
                verified_matches.push((win.clone(), report));
            }
        }

        if verified_matches.len() == 1 {
            let (window, report) = verified_matches.remove(0);
            return LocateAndVerifyResult::Verified {
                window,
                report,
                navigated: false,
            };
        }

        if verified_matches.len() > 1 {
            let summary = diag_lines.join(" | ");
            return LocateAndVerifyResult::TargetUnverified {
                reason: format!(
                    "同时存在 {} 个匹配当前条件的窗口（多候选歧义，已禁止发送任何内容）",
                    verified_matches.len()
                ),
                summary,
                force_waiting_user: true,
            };
        }

        // 若不许导航（例如刚绑定后的即时只读复核），直接返回未通过原因
        if !allow_navigation {
            let summary = diag_lines.join(" | ");
            return LocateAndVerifyResult::TargetUnverified {
                reason: format!("当前打开会话未通过四态身份核验: {summary}"),
                summary,
                force_waiting_user: false,
            };
        }

        // 步骤 4：SEARCHING_TARGET_SESSION -> SWITCHING_TARGET_SESSION -> VERIFYING_TARGET_SESSION
        self.records[idx].status = ResumeStatus::SearchingTargetSession;
        self.records[idx].uia_last_transition_at = Some(now_ts);
        log_info(
            "uia",
            &format!(
                "当前打开页面与目标会话不一致，进入 SEARCHING_TARGET_SESSION（遍历 {} 个已确认窗口寻找目标会话）",
                exposed_windows.len()
            ),
        );

        let mut nav_notes = Vec::new();
        for win in &exposed_windows {
            match adapter.search_and_switch_target_session(self.uia.as_ref(), win, &spec) {
                NavigationOutcome::Switched {
                    candidate_label,
                    method,
                    candidates_found,
                } => {
                    self.records[idx].status = ResumeStatus::SwitchingTargetSession;
                    self.records[idx].uia_last_transition_at = Some(now_ts);
                    log_info(
                        "uia",
                        &format!(
                            "进入 SWITCHING_TARGET_SESSION: 已在窗口 HWND=0x{:X} 通过 {method} 切换至候选会话 `{}` (扫描候选={candidates_found})，等待加载后重新核验",
                            win.hwnd,
                            redact_secrets(&candidate_label)
                        ),
                    );
                    if self.post_switch_wait_ms > 0 {
                        std::thread::sleep(Duration::from_millis(self.post_switch_wait_ms));
                    }

                    // 切换后必须重新读取 UIA 树并再次完整通过四态核验，绝不盲目信任点击结果！
                    self.records[idx].status = ResumeStatus::VerifyingTargetSession;
                    self.records[idx].uia_last_transition_at = Some(now_ts);
                    let Ok(post_windows) = self.uia.inspect_app_windows(client) else {
                        nav_notes.push("切换后重新读取 UIA 控件树失败".to_string());
                        continue;
                    };
                    let target_after =
                        post_windows
                            .iter()
                            .find(|w| w.hwnd == win.hwnd)
                            .or_else(|| {
                                post_windows.iter().find(|w| {
                                    matches!(
                                        adapter.identify_application(w),
                                        AppIdentityVerdict::Confirmed { .. }
                                    ) && w.accessibility_tree_exposed
                                })
                            });
                    if let Some(after_win) = target_after {
                        let post_report = adapter.verify_active_session(after_win, &spec);
                        let post_line = redact_secrets(&post_report.summary_line());
                        log_info("uia", &format!("[切换后四态复核] {post_line}"));
                        diag_lines.push(format!("切换后: {post_line}"));
                        if post_report.is_verified() {
                            return LocateAndVerifyResult::Verified {
                                window: after_win.clone(),
                                report: post_report,
                                navigated: true,
                            };
                        } else {
                            nav_notes.push(format!(
                                "已切换 `{candidate_label}` 但切换后复核未通过: {post_line}"
                            ));
                        }
                    } else {
                        nav_notes.push("切换会话后未能重新定位该应用窗口".to_string());
                    }
                }
                NavigationOutcome::Ambiguous {
                    count,
                    labels,
                    reason,
                } => {
                    let msg = format!(
                        "侧边栏/搜索命中 {count} 个同名或高度相似候选会话（{}），存在多候选歧义，严格禁止自动选择与发送: {reason}",
                        labels.join(" / ")
                    );
                    log_warn("uia", &msg);
                    diag_lines.push(msg.clone());
                    return LocateAndVerifyResult::TargetUnverified {
                        reason: msg,
                        summary: diag_lines.join(" | "),
                        force_waiting_user: true,
                    };
                }
                NavigationOutcome::NotFound {
                    candidates_checked,
                    reason,
                } => {
                    log_info(
                        "uia",
                        &format!(
                            "窗口 HWND=0x{:X} 主动搜索未命中目标会话 (检查候选={candidates_checked}): {reason}",
                            win.hwnd
                        ),
                    );
                    nav_notes.push(reason);
                }
                NavigationOutcome::Failed { reason } => {
                    log_warn(
                        "uia",
                        &format!("窗口 HWND=0x{:X} 会话切换失败: {reason}", win.hwnd),
                    );
                    nav_notes.push(reason);
                }
            }
        }

        let summary = diag_lines.join(" | ");
        let detail = if nav_notes.is_empty() {
            summary.clone()
        } else {
            format!("{} | 主动搜索记录: {}", summary, nav_notes.join("；"))
        };
        LocateAndVerifyResult::TargetUnverified {
            reason: format!(
                "未能在 {} 中定位并核验目标会话（严禁向其他会话发送内容）: {detail}",
                adapter.app_name()
            ),
            summary: detail,
            force_waiting_user: false,
        }
    }

    /// 统一处理非终态临时失败（`TARGET_NOT_FOUND` / `TARGET_UNVERIFIED`）：
    /// 保留原待恢复任务与 Thread ID；进行有限次本地只读复查；达到上限或遇到多候选歧义时转入 `WAITING_FOR_USER`。
    #[allow(clippy::too_many_arguments)]
    fn handle_recheckable_failure(
        &mut self,
        idx: usize,
        now_ts: f64,
        transient_status: ResumeStatus,
        error_class: ResumeErrorClass,
        reason: String,
        summary: String,
        force_waiting_user: bool,
    ) -> Option<ResumeNotification> {
        let rec = &mut self.records[idx];
        rec.last_verification_summary = Some(summary);
        rec.last_error_class = Some(error_class);
        rec.uia_last_transition_at = Some(now_ts);

        if force_waiting_user || rec.uia_recheck_count + 1 >= MAX_UIA_RECHECKS {
            rec.uia_recheck_count = rec.uia_recheck_count.saturating_add(1);
            rec.status = ResumeStatus::WaitingForUser;
            rec.last_error = Some(format!(
                "{reason}（原任务与 Thread ID 已保留；请在“管理任务”中点击「定位目标会话」或打开正确对话后点击「绑定当前会话」）"
            ));
            log_warn(
                "uia",
                &format!(
                    "进入 WAITING_FOR_USER（禁止发送任何内容，保留原任务）: {}",
                    rec.last_error.as_deref().unwrap_or("")
                ),
            );
            return Some(ResumeNotification {
                title: format!("{} 需手动确认或绑定目标会话", rec.client.display_zh()),
                body: reason,
                is_error: true,
            });
        }

        rec.uia_recheck_count += 1;
        rec.status = transient_status;
        rec.next_attempt_at = now_ts + self.uia_recheck_interval_secs;
        rec.last_error = Some(format!(
            "{reason}（将在 {}s 后进行第 {}/{} 次只读复查，原任务已保留）",
            self.uia_recheck_interval_secs as u64,
            rec.uia_recheck_count + 1,
            MAX_UIA_RECHECKS
        ));
        log_warn(
            "uia",
            &format!(
                "进入 {}（第 {}/{} 次有限复查，禁止发送任何内容）: {}",
                transient_status.code_str(),
                rec.uia_recheck_count,
                MAX_UIA_RECHECKS,
                rec.last_error.as_deref().unwrap_or("")
            ),
        );
        None
    }

    /// 6. VERIFYING_GENERATION：点击或发送后等待 5–30 秒，通过 UIA 核实是否真正进入生成态。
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

        if elapsed < self.verify_min_wait_secs {
            return None;
        }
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

        // 确认当前仍能找到已验证的目标会话窗口
        let verified_window = windows
            .into_iter()
            .filter(|w| {
                matches!(
                    adapter.identify_application(w),
                    AppIdentityVerdict::Confirmed { .. }
                ) && w.accessibility_tree_exposed
            })
            .find(|w| adapter.verify_active_session(w, &spec).is_verified());

        let Some(window) = verified_window else {
            self.verify_baselines.remove(&rec_id);
            let rec = &mut self.records[idx];
            rec.status = ResumeStatus::WaitingForUser;
            rec.last_error_class = Some(ResumeErrorClass::TargetUnverified);
            rec.last_error = Some(
                "续跑验证期间目标会话已切换或丢失，已停止自动操作（绝不重复发送），请人工确认"
                    .to_string(),
            );
            return Some(ResumeNotification {
                title: format!("{} 续跑验证中断", rec.client.display_zh()),
                body: rec.last_error.clone().unwrap_or_default(),
                is_error: true,
            });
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
            rec.last_active_at = Some(now_ts);
            rec.last_success_event = Some(format!("UIA 确认进入生成状态: {evidence}"));
            rec.last_error = None;
            rec.uia_last_transition_at = Some(now_ts);
            log_info(
                "uia",
                &format!("VERIFYING_GENERATION -> RUNNING: {evidence}"),
            );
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

    /// 7. RUNNING：任务确认运行后，低频识别界面生成结束状态并记录完成事件。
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
        let window = windows
            .into_iter()
            .filter(|w| {
                matches!(
                    adapter.identify_application(w),
                    AppIdentityVerdict::Confirmed { .. }
                ) && w.accessibility_tree_exposed
            })
            .find(|w| adapter.verify_active_session(w, &spec).is_verified())?;
        let after = adapter.inspect_ui_state(&window);
        self.records[idx].last_observed_ui_state = Some(after.summary.clone());

        if !after.is_generating {
            let rec = &mut self.records[idx];
            if after.quota_notice_detected {
                rec.status = ResumeStatus::WaitingForUser;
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

/// 从 `~/.codex/state_5.sqlite` + `.codex-global-state.json` 补全或刷新单个待恢复任务的真实标题、项目与消息指纹。
fn enrich_record_from_codex_store(rec: &mut PendingResume, codex_home: &Path) -> bool {
    let Some(meta) = codex_monitor::read_thread_meta(codex_home, &rec.session_id) else {
        return false;
    };
    let mut changed = false;

    if rec.cwd.trim().is_empty() && !meta.cwd.trim().is_empty() {
        rec.cwd = meta.cwd.clone();
        changed = true;
    }

    // 未被用户手动锁定时，始终以 Codex 最新真实标题刷新（支持会话重命名与自动生成标题更新）
    if !rec.manual_binding_confirmed {
        if let Some(best_title) = meta.best_session_title() {
            let needs_update = match rec.target_session_title.as_deref() {
                None => true,
                Some(cur) if cur.trim().is_empty() || is_synthetic_placeholder_title(cur) => true,
                Some(cur) if cur != best_title => true,
                _ => false,
            };
            if needs_update {
                rec.target_session_title = Some(best_title.clone());
                rec.minimal_context = best_title.clone();
                if !rec
                    .target_keywords
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(&best_title))
                {
                    rec.target_keywords.push(best_title);
                }
                changed = true;
            }
        }
    }

    if let Some(proj) = meta.project_name.filter(|s| !s.trim().is_empty()) {
        if rec.target_project_name.as_deref() != Some(proj.as_str()) {
            rec.target_project_name = Some(proj.clone());
            if proj.len() >= 2
                && !rec
                    .target_keywords
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(&proj))
            {
                rec.target_keywords.push(proj);
            }
            changed = true;
        }
    }

    for fp in meta.message_fingerprints {
        if !rec
            .target_message_fingerprints
            .iter()
            .any(|x| x.eq_ignore_ascii_case(&fp))
        {
            rec.target_message_fingerprints.push(fp);
            changed = true;
        }
    }

    changed
}

fn folder_from_path(p: &str) -> String {
    p.trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn short_id(id: &str) -> &str {
    if id.len() > 12 {
        &id[..12]
    } else {
        id
    }
}
