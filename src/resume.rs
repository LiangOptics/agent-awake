//! 额度恢复后的自动续跑引擎（持久化队列、防重入安全核查、指数退避与官方恢复接口调用）。
//!
//! 安全性原则：
//! - 只恢复确实因额度耗尽中断的任务；用户主动取消、正常完成的任务绝不恢复。
//! - 恢复前检查项目目录存在性、去重锁以及原客户端是否已自行继续执行。
//! - 严格保留原有权限与沙箱边界：绝不传递 `--dangerously-bypass-approvals-and-sandbox`、
//!   `--dangerously-skip-permissions` 或 `--dangerously-bypass-hook-trust`。
//! - Antigravity Desktop 若无官方无头续跑接口，如实标记为 `ManualOnly`，仅保留记录并发系统通知，
//!   绝不使用键鼠/坐标点击模拟冒充自动续跑。

use crate::antigravity_monitor;
use crate::codex_monitor;
use crate::config::{log_error, log_info, log_warn, pending_resumes_path, AppConfig};
use crate::models::*;
use crate::registry::{QuotaInterruptionEvent, TaskRegistry};
use crate::scheduler::WakeScheduler;
use crate::system;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

/// 官方续跑提示词（先核查现状与已完成进度，避免重复执行副作用命令）。
pub const DEFAULT_RESUME_PROMPT: &str = "继续此前因额度限制而中断的任务。首先核查项目当前状态、已有文件修改及任务进度，确认哪些操作已经完成，仅从尚未完成的位置安全继续，不要重复执行已经完成的文件删除、部署或数据库变更操作。";

/// 供托盘弹出的高价值通知事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeNotification {
    pub title: String,
    pub body: String,
    pub is_error: bool,
}

/// 额度恢复核查结果。
#[derive(Clone, Debug, PartialEq)]
pub enum QuotaCheckOutcome {
    Ready,
    StillExhausted {
        next_reset_at: Option<f64>,
        reason: String,
    },
    Unknown,
}

/// 续跑执行器抽象（便于在单元测试与无副作用集成测试中注入 FakeResumeExecutor）。
pub trait ResumeExecutor: Send + Sync {
    /// 检查原客户端是否已经自行恢复了该会话。
    fn client_already_resumed(&self, record: &PendingResume) -> bool;

    /// 按需核查额度是否已恢复。
    fn check_quota(&self, record: &PendingResume, config: &AppConfig) -> QuotaCheckOutcome;

    /// 调用受支持的官方非交互式会话恢复接口启动原会话。
    fn launch_resume(&self, record: &PendingResume, config: &AppConfig) -> AppResult<Option<i32>>;
}

/// 真实本机续跑执行器（Codex CLI `codex exec resume` + Antigravity CLI `agy --conversation --print`）。
pub struct RealResumeExecutor {
    pub codex_home: PathBuf,
    pub gemini_dir: PathBuf,
}

impl Default for RealResumeExecutor {
    fn default() -> Self {
        Self {
            codex_home: codex_monitor::CodexRolloutMonitor::default_home(),
            gemini_dir: antigravity_monitor::AntigravityMonitor::default_gemini_dir(),
        }
    }
}

impl ResumeExecutor for RealResumeExecutor {
    fn client_already_resumed(&self, record: &PendingResume) -> bool {
        match record.client {
            ResumeClientKind::Codex => {
                if let Some(meta) =
                    codex_monitor::read_thread_meta(&self.codex_home, &record.session_id)
                {
                    // 若 state_5.sqlite 中线程更新时间明显晚于中断时间，说明原客户端已继续执行
                    if (meta.updated_at as f64) > record.interrupted_at + 15.0 {
                        return true;
                    }
                }
                false
            }
            ResumeClientKind::AntigravityCli | ResumeClientKind::AntigravityDesktop => {
                antigravity_monitor::is_conversation_currently_running(
                    &self.gemini_dir,
                    &record.session_id,
                )
            }
        }
    }

    fn check_quota(&self, record: &PendingResume, config: &AppConfig) -> QuotaCheckOutcome {
        if record.client == ResumeClientKind::Codex && config.allow_codex_account_quota_check {
            match codex_monitor::query_codex_quota_readonly(&self.codex_home) {
                Ok(probe) => {
                    if probe.is_available() {
                        return QuotaCheckOutcome::Ready;
                    }
                    let next = probe.next_reset_at(now());
                    return QuotaCheckOutcome::StillExhausted {
                        next_reset_at: next,
                        reason: "ChatGPT/Codex 额度窗口尚未重置".to_string(),
                    };
                }
                Err(err) => {
                    log_warn("resume", &format!("只读额度接口检查跳过: {err}"));
                    return QuotaCheckOutcome::Unknown;
                }
            }
        }
        QuotaCheckOutcome::Unknown
    }

    fn launch_resume(&self, record: &PendingResume, config: &AppConfig) -> AppResult<Option<i32>> {
        if !record.can_auto_resume || !record.client.supports_headless_resume() {
            return Err(AppError::msg(
                "当前客户端不支持受支持的无头自动续跑，请手动在界面中继续。",
            ));
        }
        let cwd = Path::new(&record.cwd);
        if record.cwd.trim().is_empty() || !cwd.is_dir() {
            return Err(AppError::msg(format!(
                "原项目工作目录不存在或不可访问: {}",
                record.cwd
            )));
        }

        match record.client {
            ResumeClientKind::Codex => {
                let bin = codex_monitor::discover_codex_binary(config.codex_cli_path.as_deref())
                    .ok_or_else(|| AppError::msg("未找到可用的 codex.exe 可执行文件"))?;
                let mut cmd = std::process::Command::new(&bin);
                // 官方非交互式原会话续跑：
                // - 选项置于位置参数之前；
                // - 附加 --skip-git-repo-check 以兼容科研/运维非 Git 项目目录（仅跳过 .git 检查，不放宽沙箱/审批）；
                // - 严禁添加 --dangerously-bypass-approvals-and-sandbox / --dangerously-bypass-hook-trust / --trust！
                cmd.args(["exec", "resume", "--skip-git-repo-check"]);
                if let Some(model) = record.model.as_deref().filter(|m| !m.is_empty()) {
                    cmd.args(["-m", model]);
                }
                cmd.args([&record.session_id, DEFAULT_RESUME_PROMPT]);
                cmd.current_dir(cwd);
                spawn_and_verify_resume(cmd, &record.id, "codex exec resume")
            }
            ResumeClientKind::AntigravityCli => {
                let bin = antigravity_monitor::discover_agy_binary(config.agy_cli_path.as_deref())
                    .ok_or_else(|| AppError::msg("未找到可用的 agy.exe 可执行文件"))?;
                let mut cmd = std::process::Command::new(&bin);
                // 官方 agy CLI 非交互式原会话续跑：绝不使用 --dangerously-skip-permissions！
                cmd.args([
                    "--conversation",
                    &record.session_id,
                    "--print",
                    DEFAULT_RESUME_PROMPT,
                ]);
                cmd.current_dir(cwd);
                spawn_and_verify_resume(cmd, &record.id, "agy --conversation")
            }
            ResumeClientKind::AntigravityDesktop => Err(AppError::msg(
                "Antigravity Desktop 当前未提供官方无头会话继续接口，已保留记录供手动继续。",
            )),
        }
    }
}

/// 待恢复任务管理器。
pub struct ResumeManager {
    store_path: PathBuf,
    cli_exe: PathBuf,
    scheduler: Arc<dyn WakeScheduler>,
    executor: Arc<dyn ResumeExecutor>,
    records: Vec<PendingResume>,
    /// 正在尝试恢复中的 session 集合（防止并发重复启动同一会话）。
    in_flight: HashSet<String>,
    /// 是否处于测试隔离模式（禁止校验磁盘目录或可放行自定义检查）。
    pub skip_cwd_exists_check: bool,
}

impl ResumeManager {
    pub fn new(
        store_path: PathBuf,
        cli_exe: PathBuf,
        scheduler: Arc<dyn WakeScheduler>,
        executor: Arc<dyn ResumeExecutor>,
    ) -> Self {
        let records = load_records(&store_path);
        Self {
            store_path,
            cli_exe,
            scheduler,
            executor,
            records,
            in_flight: HashSet::new(),
            skip_cwd_exists_check: false,
        }
    }

    pub fn default_live(cli_exe: PathBuf) -> Self {
        Self::new(
            pending_resumes_path(),
            cli_exe,
            Arc::new(crate::scheduler::WindowsTaskScheduler),
            Arc::new(RealResumeExecutor::default()),
        )
    }

    pub fn records(&self) -> &[PendingResume] {
        &self.records
    }

    pub fn save(&self) {
        if let Ok(text) = serde_json::to_string_pretty(&self.records) {
            let _ = write_atomically(&self.store_path, format!("{text}\n").as_bytes());
        }
    }

    /// 接收任务注册表发出的额度耗尽事件，写入待续跑队列并按模式安排定时唤醒。
    pub fn enqueue_quota_event(
        &mut self,
        ev: QuotaInterruptionEvent,
        config: &AppConfig,
        now_ts: f64,
    ) -> Option<ResumeNotification> {
        // 防重复入队：同一客户端同一会话已有待处理记录则仅刷新重置时间
        if let Some(existing) = self.records.iter_mut().find(|r| {
            r.client == ev.client && r.session_id == ev.session_id && r.status.is_pending()
        }) {
            if let Some(reset_at) = ev.quota_reset_at {
                existing.quota_reset_at = Some(reset_at);
                existing.next_attempt_at = reset_at + config.reset_safety_buffer_secs as f64;
                existing.reset_time_source = ev.reset_time_source;
                self.save();
            }
            return None;
        }

        // 补全 Codex 原会话元数据（目录、沙箱、审批模式、模型）
        let (mut cwd, mut sandbox, mut approval, mut model) =
            (ev.cwd.clone(), None, None, ev.model.clone());
        if ev.client == ResumeClientKind::Codex {
            let codex_home = codex_monitor::CodexRolloutMonitor::default_home();
            if let Some(meta) = codex_monitor::read_thread_meta(&codex_home, &ev.session_id) {
                if cwd.is_empty() && !meta.cwd.is_empty() {
                    cwd = meta.cwd;
                }
                sandbox = meta.sandbox_policy;
                approval = meta.approval_mode;
                if model.is_none() {
                    model = meta.model;
                }
            }
        }

        let can_auto = ev.client.supports_headless_resume();
        let next_attempt_at = match ev.quota_reset_at {
            Some(reset_at) if reset_at > now_ts => {
                reset_at + config.reset_safety_buffer_secs as f64
            }
            _ => now_ts + config.fallback_retry_interval_secs.max(60) as f64,
        };

        let id = new_id();
        let mut record = PendingResume {
            id: id.clone(),
            client: ev.client,
            session_id: ev.session_id,
            task_id: ev.task_id,
            cwd,
            interrupted_at: ev.interrupted_at,
            reason: ev.reason,
            quota_reset_at: ev.quota_reset_at,
            reset_time_source: ev.reset_time_source,
            minimal_context: ev.minimal_context,
            sandbox_policy: sandbox,
            approval_mode: approval,
            model,
            retry_count: 0,
            max_retries: config.max_resume_retries.max(1),
            next_attempt_at,
            status: if can_auto {
                ResumeStatus::WaitingQuota
            } else {
                ResumeStatus::ManualOnly
            },
            can_auto_resume: can_auto,
            scheduler_task_name: None,
            last_error: None,
        };

        let notification = if !can_auto {
            ResumeNotification {
                title: format!("{} 因额度耗尽暂停（需手动继续）", record.client.display_zh()),
                body: format!(
                    "已保存会话 {} 的恢复记录。当前桌面客户端暂不提供官方无头续跑接口，请在额度恢复后手动继续。",
                    short_id(&record.session_id)
                ),
                is_error: false,
            }
        } else if config.auto_resume_enabled {
            let body_extra = if config.quota_wait_mode == QuotaWaitMode::EnergySaving {
                match self.scheduler.schedule_resume_wake(
                    &record.id,
                    record.next_attempt_at,
                    &self.cli_exe,
                ) {
                    Ok(task_name) => {
                        record.scheduler_task_name = Some(task_name);
                        record.status = ResumeStatus::Scheduled;
                        "（节能模式：已允许电脑睡眠并安排定时唤醒）".to_string()
                    }
                    Err(err) => {
                        record.last_error = Some(err.to_string());
                        log_warn(
                            "resume",
                            &format!("创建 WakeToRun 任务失败（不自动切入永久保活）: {err}"),
                        );
                        format!("（定时唤醒安排失败：{err}；保持节能模式，不私自切换永久保活）")
                    }
                }
            } else {
                record.status = ResumeStatus::Scheduled;
                "（可靠续跑模式：等待期间保持系统唤醒，允许息屏）".to_string()
            };
            ResumeNotification {
                title: format!("{} 额度耗尽，已安排自动续跑", record.client.display_zh()),
                body: format!(
                    "预计恢复时间：{}（来源：{}）{}",
                    format_local_time(record.next_attempt_at),
                    record.reset_time_source.label_zh(),
                    body_extra
                ),
                is_error: false,
            }
        } else {
            ResumeNotification {
                title: format!("{} 因额度耗尽暂停", record.client.display_zh()),
                body: "已记录待恢复会话（自动续跑当前为关闭状态，可在托盘手动启用或立即重试）。"
                    .to_string(),
                is_error: false,
            }
        };

        log_info(
            "resume",
            &format!(
                "登记待恢复任务 id={} client={:?} session={} next_attempt={}",
                record.id,
                record.client,
                record.session_id,
                format_local_time(record.next_attempt_at)
            ),
        );
        self.records.push(record);
        self.prune_old_terminal_records();
        self.save();
        Some(notification)
    }

    /// 取消所有待恢复任务并清理其定时唤醒计划任务。
    pub fn cancel_all(&mut self) -> usize {
        let mut count = 0;
        for rec in &mut self.records {
            if rec.status.is_pending() || rec.status == ResumeStatus::ManualOnly {
                rec.status = ResumeStatus::Canceled;
                if let Some(tn) = rec.scheduler_task_name.take() {
                    let _ = self.scheduler.delete_task(&tn);
                }
                count += 1;
            }
        }
        if count > 0 {
            self.save();
            log_info("resume", &format!("用户取消了 {count} 个待恢复任务"));
        }
        count
    }

    /// 手动立即重试所有（或指定 ID 的）可自动续跑的待恢复任务。
    pub fn request_retry_now(&mut self, id_filter: Option<&str>, now_ts: f64) -> usize {
        let mut updated = 0;
        for rec in &mut self.records {
            if id_filter.is_some_and(|id| rec.id != id) {
                continue;
            }
            if rec.can_auto_resume
                && (rec.status.is_pending() || rec.status == ResumeStatus::Failed)
            {
                rec.status = ResumeStatus::Scheduled;
                rec.next_attempt_at = now_ts;
                if rec.retry_count >= rec.max_retries {
                    rec.retry_count = rec.max_retries.saturating_sub(1);
                }
                updated += 1;
            }
        }
        if updated > 0 {
            self.save();
        }
        updated
    }

    /// 当用户切换额度等待模式或重启后同步计划任务。
    pub fn sync_schedules_for_mode(&mut self, config: &AppConfig, now_ts: f64) {
        let mut changed = false;
        for rec in &mut self.records {
            if !rec.can_auto_resume || !rec.status.is_pending() {
                continue;
            }
            if config.auto_resume_enabled && config.quota_wait_mode == QuotaWaitMode::EnergySaving {
                if rec.scheduler_task_name.is_none() && rec.next_attempt_at > now_ts {
                    if let Ok(tn) = self.scheduler.schedule_resume_wake(
                        &rec.id,
                        rec.next_attempt_at,
                        &self.cli_exe,
                    ) {
                        rec.scheduler_task_name = Some(tn);
                        rec.status = ResumeStatus::Scheduled;
                        changed = true;
                    }
                }
            } else if let Some(tn) = rec.scheduler_task_name.take() {
                let _ = self.scheduler.delete_task(&tn);
                changed = true;
            }
        }
        if changed {
            self.save();
        }
    }

    /// 定期或唤醒后触发：检查到期的待恢复任务并安全执行自动续跑。
    pub fn process_due(
        &mut self,
        now_ts: f64,
        config: &AppConfig,
        registry: &mut TaskRegistry,
    ) -> Vec<ResumeNotification> {
        let mut notifications = Vec::new();
        if !config.auto_resume_enabled {
            return notifications;
        }

        let due_indices: Vec<usize> = self
            .records
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.can_auto_resume
                    && matches!(
                        r.status,
                        ResumeStatus::WaitingQuota | ResumeStatus::Scheduled
                    )
                    && now_ts >= r.next_attempt_at
            })
            .map(|(i, _)| i)
            .collect();

        let mut modified = false;
        for idx in due_indices {
            let rec_snapshot = self.records[idx].clone();
            let dedup_key = format!("{:?}:{}", rec_snapshot.client, rec_snapshot.session_id);
            if !self.in_flight.insert(dedup_key.clone()) {
                continue;
            }

            // 1. 先检查注册表或原客户端是否已在自行执行该会话（严禁重复启动同一会话！）
            let already_in_registry = registry
                .snapshot(&self.records)
                .tasks
                .iter()
                .any(|t| t.session_id == rec_snapshot.session_id && t.state.keeps_awake());
            if already_in_registry || self.executor.client_already_resumed(&rec_snapshot) {
                let rec = &mut self.records[idx];
                rec.status = ResumeStatus::AlreadyResumedByClient;
                if let Some(tn) = rec.scheduler_task_name.take() {
                    let _ = self.scheduler.delete_task(&tn);
                }
                log_info(
                    "resume",
                    &format!("原客户端已自行继续会话 {}，跳过自动恢复", rec.session_id),
                );
                self.in_flight.remove(&dedup_key);
                modified = true;
                continue;
            }

            // 2. 校验原项目目录有效性
            if !self.skip_cwd_exists_check
                && (rec_snapshot.cwd.trim().is_empty() || !Path::new(&rec_snapshot.cwd).is_dir())
            {
                let rec = &mut self.records[idx];
                rec.status = ResumeStatus::Failed;
                rec.last_error = Some(format!("原项目目录不存在: {}", rec.cwd));
                if let Some(tn) = rec.scheduler_task_name.take() {
                    let _ = self.scheduler.delete_task(&tn);
                }
                notifications.push(ResumeNotification {
                    title: "自动续跑取消：项目目录不存在".to_string(),
                    body: format!(
                        "会话 {} 对应的目录 {} 已不存在。",
                        short_id(&rec.session_id),
                        rec.cwd
                    ),
                    is_error: true,
                });
                self.in_flight.remove(&dedup_key);
                modified = true;
                continue;
            }

            // 3. 核查额度是否已真正恢复；若未恢复则按真实重置时间或指数退避顺延
            if let QuotaCheckOutcome::StillExhausted {
                next_reset_at,
                reason,
            } = self.executor.check_quota(&rec_snapshot, config)
            {
                self.schedule_backoff(
                    idx,
                    now_ts,
                    next_reset_at,
                    &reason,
                    config,
                    &mut notifications,
                );
                self.in_flight.remove(&dedup_key);
                modified = true;
                continue;
            }

            // 4. 确认可恢复后，先向 TaskRegistry 登记运行任务并申请防睡眠保护，再拉起恢复命令！
            self.records[idx].status = ResumeStatus::Resuming;
            let agent_kind = match rec_snapshot.client {
                ResumeClientKind::Codex => AgentKind::Codex,
                ResumeClientKind::AntigravityCli | ResumeClientKind::AntigravityDesktop => {
                    AgentKind::Antigravity
                }
            };

            match self.executor.launch_resume(&rec_snapshot, config) {
                Ok(pid_opt) => {
                    let (session_id, minimal_context, cwd, model, client) = {
                        let rec = &mut self.records[idx];
                        rec.status = ResumeStatus::Resumed;
                        rec.last_error = None;
                        if let Some(tn) = rec.scheduler_task_name.take() {
                            let _ = self.scheduler.delete_task(&tn);
                        }
                        (
                            rec.session_id.clone(),
                            rec.minimal_context.clone(),
                            rec.cwd.clone(),
                            rec.model.clone(),
                            rec.client,
                        )
                    };
                    // 立即激活防睡眠保护
                    let ev = AgentEventPayload {
                        agent: agent_kind,
                        session_id: session_id.clone(),
                        event_name: "auto_resumed".to_string(),
                        state: Some(TaskState::RunningReasoning),
                        source: DetectionSource::OfficialLocalApi,
                        title: Some(format!("{minimal_context} (自动续跑)")),
                        cwd: Some(cwd),
                        detail: Some("额度恢复后已自动继续原任务".to_string()),
                        process_id: pid_opt,
                        background_pids: Vec::new(),
                        event_time: Some(now_ts),
                        quota_reset_at: None,
                        reset_time_source: None,
                        error_message: None,
                        fully_idle: None,
                        model,
                        client_kind: Some(client),
                    };
                    registry.ingest_event(ev, &self.records);
                    log_info(
                        "resume",
                        &format!(
                            "自动续跑成功: {} session={} pid={:?}",
                            client.display_zh(),
                            session_id,
                            pid_opt
                        ),
                    );
                    notifications.push(ResumeNotification {
                        title: format!("{} 自动续跑已启动", client.display_zh()),
                        body: format!(
                            "已继续原会话 {} 并重新开启防睡眠保护。",
                            short_id(&session_id)
                        ),
                        is_error: false,
                    });
                }
                Err(err) => {
                    log_error("resume", &format!("自动续跑启动失败: {err}"));
                    self.schedule_backoff(
                        idx,
                        now_ts,
                        None,
                        &err.to_string(),
                        config,
                        &mut notifications,
                    );
                    // 恢复失败时确保释放无用的保活请求
                    registry.reconcile_power(&self.records);
                }
            }

            self.in_flight.remove(&dedup_key);
            modified = true;
        }

        if modified {
            self.save();
        }
        notifications
    }

    fn schedule_backoff(
        &mut self,
        idx: usize,
        now_ts: f64,
        hint_reset_at: Option<f64>,
        reason: &str,
        config: &AppConfig,
        notifications: &mut Vec<ResumeNotification>,
    ) {
        let rec = &mut self.records[idx];
        rec.retry_count += 1;
        rec.last_error = Some(reason.to_string());
        if let Some(tn) = rec.scheduler_task_name.take() {
            let _ = self.scheduler.delete_task(&tn);
        }
        if rec.retry_count >= rec.max_retries {
            rec.status = ResumeStatus::Failed;
            notifications.push(ResumeNotification {
                title: format!(
                    "{} 自动续跑失败（已达最大重试次数）",
                    rec.client.display_zh()
                ),
                body: format!(
                    "会话 {} 重试 {} 次仍失败：{reason}",
                    short_id(&rec.session_id),
                    rec.retry_count
                ),
                is_error: true,
            });
            return;
        }
        // 指数退避：120s, 240s, 480s, 960s, 1800s（若接口给出了更晚的真实重置时间则采用重置时间）
        let backoff = (120.0 * 2f64.powi((rec.retry_count - 1) as i32)).min(1800.0);
        let next_ts = hint_reset_at
            .filter(|&t| t > now_ts)
            .map(|t| t + config.reset_safety_buffer_secs as f64)
            .unwrap_or(now_ts + backoff);
        rec.next_attempt_at = next_ts;
        rec.status = ResumeStatus::Scheduled;
        if config.quota_wait_mode == QuotaWaitMode::EnergySaving {
            if let Ok(tn) =
                self.scheduler
                    .schedule_resume_wake(&rec.id, rec.next_attempt_at, &self.cli_exe)
            {
                rec.scheduler_task_name = Some(tn);
            }
        }
        log_warn(
            "resume",
            &format!(
                "会话 {} 续跑延迟（第 {}/{} 次），下次尝试：{}，原因：{}",
                rec.session_id,
                rec.retry_count,
                rec.max_retries,
                format_local_time(next_ts),
                reason
            ),
        );
    }

    fn prune_old_terminal_records(&mut self) {
        if self.records.len() > 40 {
            let mut active: Vec<PendingResume> = self
                .records
                .iter()
                .filter(|r| r.status.is_pending() || r.status == ResumeStatus::ManualOnly)
                .cloned()
                .collect();
            let mut finished: Vec<PendingResume> = self
                .records
                .iter()
                .filter(|r| !r.status.is_pending() && r.status != ResumeStatus::ManualOnly)
                .cloned()
                .collect();
            if finished.len() > 20 {
                let start = finished.len() - 20;
                finished = finished.split_off(start);
            }
            active.extend(finished);
            self.records = active;
        }
    }

    pub fn cleanup_all_schedules(&self) -> usize {
        self.scheduler.delete_all_owned_tasks().unwrap_or(0)
    }
}

fn load_records(path: &Path) -> Vec<PendingResume> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn short_id(id: &str) -> &str {
    if id.len() > 12 {
        &id[..12]
    } else {
        id
    }
}

/// 启动官方续跑子进程，将 stderr 落盘并在 1.2 秒内检查是否瞬间非零退出，避免将启动报错误报为“续跑成功”。
fn spawn_and_verify_resume(
    mut cmd: std::process::Command,
    resume_id: &str,
    label: &str,
) -> AppResult<Option<i32>> {
    let err_log =
        crate::config::log_dir().join(format!("resume-{}.stderr.log", short_id(resume_id)));
    if let Some(parent) = err_log.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let stderr_stdio = fs::File::create(&err_log)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr_stdio);
    system::detach_command(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::msg(format!("启动 {label} 失败: {e}")))?;
    let pid = child.id() as i32;

    // 短暂观察 1.2 秒：若 CLI 参数校验或环境检查立即失败，立刻捕获真实退出码与 stderr
    for _ in 0..6 {
        std::thread::sleep(std::time::Duration::from_millis(200));
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(Some(pid));
                }
                let detail = fs::read(&err_log)
                    .map(|b| system::decode_windows_output(&b))
                    .unwrap_or_default();
                let snippet: String = detail.trim().chars().take(240).collect();
                return Err(AppError::msg(format!(
                    "{label} 启动后立即失败 ({status}): {snippet}"
                )));
            }
            Ok(None) => {}
            Err(_) => break,
        }
    }
    Ok(Some(pid))
}

/// 供单元测试与集成测试使用的模拟续跑执行器。
#[derive(Clone, Default)]
pub struct FakeResumeExecutor {
    pub already_resumed_sessions: Arc<Mutex<HashSet<String>>>,
    pub quota_outcome: Arc<Mutex<Option<QuotaCheckOutcome>>>,
    pub launched_sessions: Arc<Mutex<Vec<String>>>,
    pub fail_launch: Arc<Mutex<bool>>,
}

impl ResumeExecutor for FakeResumeExecutor {
    fn client_already_resumed(&self, record: &PendingResume) -> bool {
        self.already_resumed_sessions
            .lock()
            .unwrap()
            .contains(&record.session_id)
    }

    fn check_quota(&self, _record: &PendingResume, _config: &AppConfig) -> QuotaCheckOutcome {
        self.quota_outcome
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(QuotaCheckOutcome::Ready)
    }

    fn launch_resume(&self, record: &PendingResume, _config: &AppConfig) -> AppResult<Option<i32>> {
        if *self.fail_launch.lock().unwrap() {
            return Err(AppError::msg("模拟续跑命令失败"));
        }
        self.launched_sessions
            .lock()
            .unwrap()
            .push(record.session_id.clone());
        Ok(Some(9999))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::power::FakePower;
    use crate::scheduler::FakeScheduler;

    fn sample_quota_event(
        client: ResumeClientKind,
        sid: &str,
        reset_at: f64,
    ) -> QuotaInterruptionEvent {
        QuotaInterruptionEvent {
            client,
            session_id: sid.to_string(),
            task_id: "t-1".to_string(),
            cwd: "E:\\TestProj".to_string(),
            interrupted_at: 1_000_000.0,
            reason: "usage_limit_exceeded".to_string(),
            quota_reset_at: Some(reset_at),
            reset_time_source: ResetTimeSource::RateLimitTimestamp,
            minimal_context: "Codex · TestProj".to_string(),
            model: Some("gpt-6.1-sol".to_string()),
        }
    }

    #[test]
    fn full_quota_wait_wake_resume_and_dedup_lifecycle() {
        let dir = std::env::temp_dir().join(format!("agent-awake-resume-{}", new_id()));
        let store = dir.join("pending_resumes.json");
        let sched = Arc::new(FakeScheduler::default());
        let exec = Arc::new(FakeResumeExecutor::default());
        let power = FakePower::default();
        let clock = Arc::new(Mutex::new(1_000_000.0));
        let c = clock.clone();
        let mut reg = TaskRegistry::with_providers(
            Box::new(power.clone()),
            AppConfig::default(),
            Box::new(move || *c.lock().unwrap()),
            Box::new(|pid| Some(format!("id-{pid}"))),
        );
        let cfg = AppConfig::default();

        let mut mgr = ResumeManager::new(
            store.clone(),
            PathBuf::from("C:\\Tools\\agent-awake.exe"),
            sched.clone(),
            exec.clone(),
        );
        mgr.skip_cwd_exists_check = true;

        // 1. 入队并创建 WakeToRun 计划任务
        let n = mgr.enqueue_quota_event(
            sample_quota_event(ResumeClientKind::Codex, "s-1", 1_003_600.0),
            &cfg,
            1_000_000.0,
        );
        assert!(n.is_some());
        assert_eq!(sched.list_owned_tasks().unwrap().len(), 1);
        assert!(!power.active(), "模式 A 等待期间允许睡眠");

        // 2. 模拟程序重启后从持久化文件恢复队列
        let mut mgr2 = ResumeManager::new(
            store.clone(),
            PathBuf::from("C:\\Tools\\agent-awake.exe"),
            sched.clone(),
            exec.clone(),
        );
        mgr2.skip_cwd_exists_check = true;
        assert_eq!(mgr2.records().len(), 1);

        // 3. 到达恢复时间前额度尚未恢复 -> 指数退避重试
        *exec.quota_outcome.lock().unwrap() = Some(QuotaCheckOutcome::StillExhausted {
            next_reset_at: Some(1_004_000.0),
            reason: "未重置".into(),
        });
        *clock.lock().unwrap() = 1_003_630.0;
        mgr2.process_due(1_003_630.0, &cfg, &mut reg);
        assert_eq!(mgr2.records()[0].retry_count, 1);
        assert!(exec.launched_sessions.lock().unwrap().is_empty());

        // 4. 额度真正恢复 -> 续跑成功并重新阻止睡眠，且绝不重复启动
        *exec.quota_outcome.lock().unwrap() = Some(QuotaCheckOutcome::Ready);
        *clock.lock().unwrap() = 1_004_030.0;
        let notes = mgr2.process_due(1_004_030.0, &cfg, &mut reg);
        assert_eq!(notes.len(), 1);
        assert_eq!(mgr2.records()[0].status, ResumeStatus::Resumed);
        assert_eq!(exec.launched_sessions.lock().unwrap().len(), 1);
        assert!(power.active(), "续跑成功后必须重新阻止睡眠");
        assert!(sched.list_owned_tasks().unwrap().is_empty());

        // 再次 tick 不得重复启动同一任务
        mgr2.process_due(1_004_050.0, &cfg, &mut reg);
        assert_eq!(exec.launched_sessions.lock().unwrap().len(), 1);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn skips_when_client_already_resumed_and_marks_antigravity_desktop_manual() {
        let dir = std::env::temp_dir().join(format!("agent-awake-resume2-{}", new_id()));
        let store = dir.join("pending_resumes.json");
        let sched = Arc::new(FakeScheduler::default());
        let exec = Arc::new(FakeResumeExecutor::default());
        let mut reg = TaskRegistry::new(Box::new(FakePower::default()), AppConfig::default());
        let cfg = AppConfig::default();

        let mut mgr = ResumeManager::new(
            store,
            PathBuf::from("C:\\Tools\\agent-awake.exe"),
            sched.clone(),
            exec.clone(),
        );
        mgr.skip_cwd_exists_check = true;

        // Codex 会话已被原客户端自行恢复
        exec.already_resumed_sessions
            .lock()
            .unwrap()
            .insert("s-already".into());
        mgr.enqueue_quota_event(
            sample_quota_event(ResumeClientKind::Codex, "s-already", 1_000_100.0),
            &cfg,
            1_000_000.0,
        );
        mgr.process_due(1_000_200.0, &cfg, &mut reg);
        assert_eq!(
            mgr.records()[0].status,
            ResumeStatus::AlreadyResumedByClient
        );
        assert!(exec.launched_sessions.lock().unwrap().is_empty());

        // Antigravity Desktop 诚实标记为 ManualOnly
        mgr.enqueue_quota_event(
            sample_quota_event(
                ResumeClientKind::AntigravityDesktop,
                "agy-desk-1",
                1_000_500.0,
            ),
            &cfg,
            1_000_000.0,
        );
        assert_eq!(mgr.records()[1].status, ResumeStatus::ManualOnly);
        assert!(!mgr.records()[1].can_auto_resume);

        // 用户取消待恢复任务后不再执行
        mgr.enqueue_quota_event(
            sample_quota_event(ResumeClientKind::Codex, "s-cancel", 1_000_500.0),
            &cfg,
            1_000_000.0,
        );
        assert!(mgr.cancel_all() >= 1);
        mgr.process_due(1_001_000.0, &cfg, &mut reg);
        assert!(exec.launched_sessions.lock().unwrap().is_empty());

        let _ = fs::remove_dir_all(dir);
    }
}
