//! 统一数据模型、IPC 协议与公共辅助函数。
//! 部分协议设计参考并改编自 Barista (Copyright (c) 2026 Connor Bescos, MIT License)。

use serde::{Deserialize, Serialize};
use std::fmt;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 受支持的 AI Agent 类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Codex,
    Antigravity,
    Manual,
}

impl AgentKind {
    pub fn display_zh(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::Manual => "手动保持唤醒",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "codex" => Some(Self::Codex),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }
}

/// 任务运行细粒度状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// 正在推理或等待模型响应（即使本地 CPU ≈ 0% 也必须保持唤醒）。
    RunningReasoning,
    /// 正在调用工具或执行本地命令。
    RunningTool,
    /// 正在执行 SSH / SCP / Rsync 等远程命令。
    RunningRemoteSsh,
    /// 存在仍在运行的后台子任务。
    BackgroundSubtask,
    /// 网络重连 / 模型请求重试中。
    NetworkReconnecting,
    /// 等待用户确认 / 审批。
    WaitingUserApproval,
    /// 收到可靠结束事件，进入延迟复核窗口（默认 30 秒）。
    FinishingGrace,
    /// 因额度耗尽暂停，等待自动续跑或人工处理。
    QuotaExhausted,
    /// 正常完成。
    Completed,
    /// 用户主动取消（禁止自动续跑）。
    Canceled,
    /// 异常退出或失败。
    Failed,
}

impl TaskState {
    /// 该状态是否代表有效活跃任务（应阻止自动睡眠）。
    pub fn keeps_awake(self) -> bool {
        matches!(
            self,
            Self::RunningReasoning
                | Self::RunningTool
                | Self::RunningRemoteSsh
                | Self::BackgroundSubtask
                | Self::NetworkReconnecting
                | Self::WaitingUserApproval
                | Self::FinishingGrace
        )
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::RunningReasoning => "推理/等待模型响应",
            Self::RunningTool => "调用工具/执行命令",
            Self::RunningRemoteSsh => "执行 SSH 远程任务",
            Self::BackgroundSubtask => "后台子任务运行中",
            Self::NetworkReconnecting => "网络重连中",
            Self::WaitingUserApproval => "等待用户确认",
            Self::FinishingGrace => "结束复核中",
            Self::QuotaExhausted => "额度耗尽等待恢复",
            Self::Completed => "已完成",
            Self::Canceled => "已取消",
            Self::Failed => "异常退出",
        }
    }
}

/// 任务检测信号来源（严格区分可靠事件与启发式推断）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectionSource {
    /// 官方生命周期 Hooks（最高优先级）。
    ReliableHook,
    /// 官方本地状态接口或只读状态数据库（如 Antigravity ConversationService / DB）。
    OfficialLocalApi,
    /// 结构化任务日志（如 Codex rollout JSONL）。
    StructuredLog,
    /// MCP 保活租约与心跳。
    McpLease,
    /// 进程树/活动启发式辅助推断（非主触发源，仅辅助校核）。
    HeuristicProcessTree,
    /// 用户手动临时保持唤醒。
    ManualHold,
}

impl DetectionSource {
    pub fn is_reliable(self) -> bool {
        matches!(
            self,
            Self::ReliableHook
                | Self::OfficialLocalApi
                | Self::StructuredLog
                | Self::McpLease
                | Self::ManualHold
        )
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::ReliableHook => "官方 Hooks",
            Self::OfficialLocalApi => "官方本地状态接口",
            Self::StructuredLog => "结构化任务日志",
            Self::McpLease => "MCP 保活租约",
            Self::HeuristicProcessTree => "进程树辅助推断",
            Self::ManualHold => "用户手动保活",
        }
    }
}

/// 额度等待期间的睡眠策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaWaitMode {
    /// 模式 A（默认）：节能模式。释放防睡眠允许系统正常睡眠，并创建 WakeToRun 定时唤醒任务。
    #[default]
    EnergySaving,
    /// 模式 B（用户主动开启）：可靠续跑模式。等待期间保持系统唤醒但允许显示器关闭。
    ReliableResume,
}

impl QuotaWaitMode {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::EnergySaving => "模式 A：节能模式（允许睡眠 + 定时唤醒）",
            Self::ReliableResume => "模式 B：可靠续跑模式（保持系统唤醒，允许息屏）",
        }
    }
}

/// 额度重置时间来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetTimeSource {
    /// 来自日志中 `rate_limits.*.resets_at` 精确 Unix 时间戳。
    RateLimitTimestamp,
    /// 从错误信息文本解析出的本地恢复时间。
    ErrorMessageParsed,
    /// 通过只读账户额度接口获取的重置时间戳。
    AccountApi,
    /// 无法获取真实恢复时间时使用用户配置的重试间隔。
    ConfiguredFallback,
}

impl ResetTimeSource {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::RateLimitTimestamp => "官方额度窗口重置时间戳",
            Self::ErrorMessageParsed => "错误信息解析时间",
            Self::AccountApi => "只读账户额度接口",
            Self::ConfiguredFallback => "配置默认重试间隔",
        }
    }
}

/// 单个活跃或复核中的任务条目。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    pub agent: AgentKind,
    pub session_id: String,
    pub title: String,
    pub cwd: Option<String>,
    pub state: TaskState,
    pub source: DetectionSource,
    pub started_at: f64,
    pub last_event_at: f64,
    pub last_event_seq: u64,
    /// 收到结束信号后的复核截止时间。
    pub grace_until: Option<f64>,
    /// 进入等待用户确认的时间。
    pub approval_since: Option<f64>,
    /// 关联的客户端进程 PID 及创建时间指纹（防 PID 复用）。
    pub process_id: Option<i32>,
    pub process_identity: Option<String>,
    /// 明确追踪的关联后台子进程（pid, identity）。
    #[serde(default)]
    pub background_pids: Vec<(i32, String)>,
    /// 租约硬上限（仅用于 MCP/手动定时；真实 Agent 长任务不因超时被误判为僵尸）。
    pub expires_at: Option<f64>,
    pub detail: Option<String>,
}

/// 待自动续跑任务所属的客户端子类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeClientKind {
    Codex,
    AntigravityCli,
    AntigravityDesktop,
}

impl ResumeClientKind {
    pub fn display_zh(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::AntigravityCli => "Antigravity CLI (agy)",
            Self::AntigravityDesktop => "Antigravity Desktop",
        }
    }

    pub fn supports_headless_resume(self) -> bool {
        matches!(self, Self::Codex | Self::AntigravityCli)
    }
}

/// 待续跑任务状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeStatus {
    /// 等待额度恢复。
    WaitingQuota,
    /// 已安排定时唤醒/触发。
    Scheduled,
    /// 正在执行续跑命令。
    Resuming,
    /// 已成功续跑。
    Resumed,
    /// 原客户端已自行继续执行，已跳过。
    AlreadyResumedByClient,
    /// 客户端不支持无头自动续跑，仅保留记录并通知用户。
    ManualOnly,
    /// 用户主动取消。
    Canceled,
    /// 达到最大重试次数或不可恢复失败。
    Failed,
}

impl ResumeStatus {
    pub fn is_pending(self) -> bool {
        matches!(self, Self::WaitingQuota | Self::Scheduled | Self::Resuming)
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::WaitingQuota => "等待额度恢复",
            Self::Scheduled => "已安排定时恢复",
            Self::Resuming => "正在自动续跑",
            Self::Resumed => "已成功续跑",
            Self::AlreadyResumedByClient => "原客户端已继续（已跳过）",
            Self::ManualOnly => "需手动继续（客户端不支持无头恢复）",
            Self::Canceled => "已取消",
            Self::Failed => "自动恢复失败",
        }
    }
}

/// 持久化保存的待续跑记录（仅保存必要上下文，不存任何 Token/Cookie/私钥）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingResume {
    pub id: String,
    pub client: ResumeClientKind,
    pub session_id: String,
    pub task_id: String,
    pub cwd: String,
    pub interrupted_at: f64,
    pub reason: String,
    pub quota_reset_at: Option<f64>,
    pub reset_time_source: ResetTimeSource,
    pub minimal_context: String,
    /// 原会话沙箱策略（如 read-only / workspace-write / managed），恢复时只保持或更严，绝不提权。
    pub sandbox_policy: Option<String>,
    /// 原会话审批策略（如 on-request / never），绝不擅自放宽。
    pub approval_mode: Option<String>,
    pub model: Option<String>,
    pub retry_count: u32,
    pub max_retries: u32,
    pub next_attempt_at: f64,
    pub status: ResumeStatus,
    pub can_auto_resume: bool,
    pub scheduler_task_name: Option<String>,
    pub last_error: Option<String>,
}

/// 系统托盘指示灯颜色。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayColor {
    /// 存在有效运行任务，正在阻止睡眠。
    Green,
    /// 所有任务空闲，允许睡眠。
    Gray,
    /// 任务因额度限制暂停，等待恢复。
    Yellow,
    /// 检测模块或任务恢复异常。
    Red,
}

/// 单 Agent 汇总状态。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentSummary {
    pub running: bool,
    pub active_task_count: usize,
    pub state_label: String,
    pub sources: Vec<String>,
    pub hooks_installed: bool,
}

/// 对外（CLI / 托盘 UI / MCP）暴露的完整状态快照。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub version: String,
    pub updated_at: f64,
    pub preventing_sleep: bool,
    pub prevent_reason: String,
    pub power_paused: bool,
    pub manual_hold_until: Option<f64>,
    pub tray_color: TrayColor,
    pub total_active_tasks: usize,
    pub codex: AgentSummary,
    pub antigravity: AgentSummary,
    pub detection_sources: Vec<String>,
    pub tasks: Vec<TaskRecord>,
    pub auto_resume_enabled: bool,
    pub quota_wait_mode: QuotaWaitMode,
    pub pending_resumes: Vec<PendingResume>,
    pub next_resume_at: Option<f64>,
    pub last_error: Option<String>,
    pub last_wake_source: Option<String>,
}

/// 进程间控制动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    Status,
    ReportEvent,
    McpAcquire,
    McpHeartbeat,
    McpRelease,
    SetPauseGuard,
    SetManualHold,
    SetAutoResume,
    SetQuotaWaitMode,
    CancelPendingResumes,
    RetryResumeNow,
    TriggerResumeTick,
    Shutdown,
}

/// 由 Hook / CLI / MCP / 计划任务上报的事件载荷。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentEventPayload {
    pub agent: AgentKind,
    pub session_id: String,
    pub event_name: String,
    pub state: Option<TaskState>,
    pub source: DetectionSource,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub detail: Option<String>,
    pub process_id: Option<i32>,
    pub background_pids: Vec<i32>,
    pub event_time: Option<f64>,
    pub quota_reset_at: Option<f64>,
    pub reset_time_source: Option<ResetTimeSource>,
    pub error_message: Option<String>,
    pub fully_idle: Option<bool>,
    pub model: Option<String>,
    pub client_kind: Option<ResumeClientKind>,
}

/// IPC 控制请求。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ControlRequest {
    pub action: ControlAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<AgentEventPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_id: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_wait_mode: Option<QuotaWaitMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ControlRequest {
    pub fn simple(action: ControlAction) -> Self {
        Self {
            action,
            event: None,
            id: None,
            title: None,
            seconds: None,
            process_id: None,
            flag: None,
            quota_wait_mode: None,
            detail: None,
        }
    }
}

/// IPC 控制应答。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ControlReply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ControlReply {
    pub fn ok(status: StatusSnapshot) -> Self {
        Self {
            ok: true,
            task_id: None,
            status: Some(status),
            message: None,
            error: None,
        }
    }

    pub fn fail(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            task_id: None,
            status: None,
            message: None,
            error: Some(error.into()),
        }
    }
}

/// 统一错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppError {
    Message(String),
    Unreachable(String),
}

impl AppError {
    pub fn msg(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(s) | Self::Unreachable(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for AppError {}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        Self::Message(err.to_string())
    }
}

pub type AppResult<T> = std::result::Result<T, AppError>;

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn format_rfc3339(seconds: f64) -> String {
    let whole = seconds.floor() as i64;
    chrono::DateTime::from_timestamp(whole, 0)
        .unwrap_or_default()
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

pub fn format_local_time(seconds: f64) -> String {
    let whole = seconds.floor() as i64;
    match chrono::DateTime::from_timestamp(whole, 0) {
        Some(utc) => utc
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        None => "未知".to_string(),
    }
}

pub fn parse_rfc3339(text: &str) -> Option<f64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(text).ok()?;
    Some(parsed.timestamp() as f64 + f64::from(parsed.timestamp_subsec_nanos()) / 1e9)
}

/// 原子写入文件（先写临时文件再 rename，防止中断损坏）。
pub fn write_atomically(path: &std::path::Path, data: &[u8]) -> AppResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}-{}", std::process::id(), now() as u64));
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, data)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        // Windows 下目标文件存在时 rename 可能失败，先覆盖再删临时文件
        if path.exists() {
            let _ = std::fs::copy(&tmp, path);
            let _ = std::fs::remove_file(&tmp);
            return Ok(());
        }
        let _ = std::fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

/// 去除 Windows `\\?\` 长路径前缀。
pub fn strip_verbatim_prefix(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        if !rest.starts_with("UNC\\") {
            return rest.to_string();
        }
    }
    raw.to_string()
}
