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

/// 睡眠策略（决定系统默认电源保护行为与额度等待期间策略）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaWaitMode {
    /// 节能睡眠（默认）：空闲时允许系统睡眠，并创建 WakeToRun 定时唤醒任务。
    #[default]
    EnergySaving,
    /// 保持唤醒（用户主动开启）：立即禁止 Windows 系统睡眠，允许显示器正常关闭。
    ReliableResume,
}

impl QuotaWaitMode {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::EnergySaving => "节能睡眠（允许睡眠 + 定时唤醒）",
            Self::ReliableResume => "保持唤醒（不休眠，允许息屏）",
        }
    }
}

/// 唯一权威系统电源生效状态（由状态管理器统一计算，同步驱动 Windows 电源 API、主界面、右上角徽章与托盘）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectivePowerState {
    /// 空闲，允许系统睡眠 (`AUTO_IDLE`)。
    #[default]
    AutoIdle,
    /// 有活跃 AI 任务运行，禁止系统睡眠 (`TASK_KEEP_AWAKE`)。
    TaskKeepAwake,
    /// 用户主动设置保持唤醒，禁止系统睡眠，允许息屏 (`MANUAL_KEEP_AWAKE`)。
    ManualKeepAwake,
    /// 临时保持唤醒生效中，尚未到期 (`TEMPORARY_KEEP_AWAKE`)。
    TemporaryKeepAwake,
    /// 正在执行 UIA 自动续跑，暂时保持系统唤醒 (`RESUME_KEEP_AWAKE`)。
    ResumeKeepAwake,
    /// Windows 电源请求失败 (`POWER_REQUEST_FAILED`)。
    PowerRequestFailed,
}

impl EffectivePowerState {
    pub fn code_str(self) -> &'static str {
        match self {
            Self::AutoIdle => "AUTO_IDLE",
            Self::TaskKeepAwake => "TASK_KEEP_AWAKE",
            Self::ManualKeepAwake => "MANUAL_KEEP_AWAKE",
            Self::TemporaryKeepAwake => "TEMPORARY_KEEP_AWAKE",
            Self::ResumeKeepAwake => "RESUME_KEEP_AWAKE",
            Self::PowerRequestFailed => "POWER_REQUEST_FAILED",
        }
    }

    pub fn is_keeping_awake(self) -> bool {
        matches!(
            self,
            Self::TaskKeepAwake
                | Self::ManualKeepAwake
                | Self::TemporaryKeepAwake
                | Self::ResumeKeepAwake
        )
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::AutoIdle => "空闲 · 允许睡眠",
            Self::TaskKeepAwake => "运行中 · 阻止睡眠",
            Self::ManualKeepAwake => "保持唤醒 · 允许息屏",
            Self::TemporaryKeepAwake => "临时保持 · 允许息屏",
            Self::ResumeKeepAwake => "UIA 续跑 · 保持唤醒",
            Self::PowerRequestFailed => "电源请求失败",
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
    /// 用户手动创建的定时唤醒与恢复任务时间。
    UserScheduled,
}

impl ResetTimeSource {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::RateLimitTimestamp => "官方额度窗口重置时间戳",
            Self::ErrorMessageParsed => "错误信息解析时间",
            Self::AccountApi => "只读账户额度接口",
            Self::ConfiguredFallback => "配置默认重试间隔",
            Self::UserScheduled => "用户手动定时",
        }
    }
}

/// 手动新建自动唤醒与恢复任务草稿载荷（由 UI 弹窗或 CLI 提交至守护进程）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ManualResumeDraft {
    pub client: ResumeClientKind,
    pub scheduled_at: f64,
    pub session_title: String,
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub message_fingerprints: Vec<String>,
    #[serde(default)]
    pub window_title: Option<String>,
    #[serde(default)]
    pub app_path: Option<String>,
    #[serde(default)]
    pub manual_binding_confirmed: bool,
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
    /// Codex 任务运行模式标识（Desktop 交互模式 vs CLI 无人值守模式）。
    #[serde(default)]
    pub execution_mode: Option<CodexExecutionMode>,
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
            Self::Codex => "Codex Desktop",
            Self::AntigravityCli => "Antigravity Desktop",
            Self::AntigravityDesktop => "Antigravity Desktop",
        }
    }

    pub fn supports_uia_resume(self) -> bool {
        matches!(
            self,
            Self::Codex | Self::AntigravityDesktop | Self::AntigravityCli
        )
    }

    pub fn is_codex(self) -> bool {
        matches!(self, Self::Codex)
    }
}

/// 统一桌面自动续跑运行模式（v0.2.1 彻底移除 CLI 无人值守模式与 Fork，统一为 Windows 原生 UIA）。
/// 保留历史 serde 别名以便平滑兼容旧 `config.json` 与 `pending_resumes.json`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexExecutionMode {
    #[default]
    #[serde(alias = "desktop_interactive", alias = "cli_unattended")]
    DesktopUia,
}

impl CodexExecutionMode {
    pub fn code_str(self) -> &'static str {
        match self {
            Self::DesktopUia => "DESKTOP_UIA",
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::DesktopUia => "Desktop UIA 自动续跑",
        }
    }

    pub fn description_zh(self) -> &'static str {
        "通过 Windows 原生 UI Automation 操作原会话，不使用 CLI，不创建 Fork。"
    }

    pub fn badge_zh(self) -> &'static str {
        match self {
            Self::DesktopUia => "Desktop UIA",
        }
    }

    /// 兼容元数据推导入口（v0.2.1 统一归入 DesktopUia）。
    pub fn infer_from_metadata(_source: Option<&str>, _originator: Option<&str>) -> Self {
        Self::DesktopUia
    }
}

/// 额度耗尽窗口分类（严格区分 5 小时、每周、双重耗尽与其他限制）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaWindowKind {
    FiveHour,
    Weekly,
    Both,
    Other,
    #[default]
    Unknown,
}

impl QuotaWindowKind {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::FiveHour => "5 小时额度窗口",
            Self::Weekly => "每周额度窗口",
            Self::Both => "5 小时与每周额度均已耗尽",
            Self::Other => "其他模型或功能限制",
            Self::Unknown => "未知额度窗口",
        }
    }
}

/// 续跑失败/阻塞错误分类（驱动严格熔断、有限网络退避或人工介入提示）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeErrorClass {
    /// 401 未认证：立即熔断，通知用户。
    AuthUnauthorized,
    /// 403 无权限/封禁：立即熔断，通知用户。
    AuthForbidden,
    /// 429 明确额度耗尽：等待官方额度重置。
    QuotaExhausted429,
    /// 429 但无明确额度重置信息：暂停并通知，不快速重试。
    RateLimitAmbiguous429,
    /// 502/503/504、DNS、连接超时等临时网络错误：1/3/5 分钟有限退避（最多 3 次）。
    TransientNetwork,
    /// 历史兼容项（UIA 模式不再将桌面端持锁视为冲突）。
    WriterLockConflict,
    /// 目标窗口/会话不存在。
    ThreadNotFound,
    /// 目标会话无法可靠匹配或存在多候选歧义（防发错对话，严格中止）。
    TargetUnverified,
    /// Windows 桌面处于锁屏状态（禁止绕过锁屏，等待用户解锁）。
    SessionLocked,
    /// 目标应用未向 Windows UIA 暴露所需可访问控件树。
    UiaUnsupported,
    /// UIA 探测或生成确认超时。
    UiaTimeout,
    /// 需要用户审批确认：暂停任务等待人工批准。
    ApprovalRequired,
    /// 原会话不可自动恢复（需人工处理）。
    SessionUnrecoverable,
    /// 未知错误：立即熔断，不盲目重试。
    Unknown,
}

impl ResumeErrorClass {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::AuthUnauthorized => "认证失败 (401)",
            Self::AuthForbidden => "权限受限 (403)",
            Self::QuotaExhausted429 => "额度耗尽 (429)",
            Self::RateLimitAmbiguous429 => "限流但无明确重置时间 (429)",
            Self::TransientNetwork => "临时网络故障",
            Self::WriterLockConflict => "会话状态占用",
            Self::ThreadNotFound => "目标窗口或会话未找到",
            Self::TargetUnverified => "目标会话未通过安全验证",
            Self::SessionLocked => "系统处于锁屏状态",
            Self::UiaUnsupported => "应用未暴露完整 UIA 控件树",
            Self::UiaTimeout => "UIA 续跑确认超时",
            Self::ApprovalRequired => "等待人工审批",
            Self::SessionUnrecoverable => "原会话需人工恢复",
            Self::Unknown => "未知错误（已熔断）",
        }
    }
}

/// 待续跑任务状态（原生 Windows UIA 主动寻路与四态核验完整状态机，兼容旧版持久化 JSON 别名）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeStatus {
    /// 等待额度恢复 (`WAITING_FOR_RESET`，兼容历史 `waiting_quota` / `scheduled`)。
    #[serde(alias = "waiting_quota", alias = "scheduled")]
    WaitingReset,
    /// Windows 睡眠/休眠唤醒后静置稳定（30–60 秒）(`SYSTEM_RESUME`，兼容历史 `waiting_system_resume`)。
    #[serde(alias = "waiting_system_resume")]
    SystemResume,
    /// 临时申请显示器亮屏准备 UIA 检测 (`WAITING_FOR_DISPLAY`)。
    WaitingForDisplay,
    /// 枚举全部候选应用窗口并识别应用身份 (`FINDING_APPLICATION`)。
    #[serde(alias = "check_session_unlocked", alias = "find_target_window")]
    FindingApplication,
    /// 通过 UIA 左侧栏、项目树与搜索框主动寻找目标会话 (`SEARCHING_TARGET_SESSION`)。
    SearchingTargetSession,
    /// 通过 UIA Invoke/SelectionItem 切换到目标会话并等待加载 (`SWITCHING_TARGET_SESSION`)。
    SwitchingTargetSession,
    /// 四态交叉核验目标会话身份 (`VERIFYING_TARGET_SESSION`)。
    #[serde(alias = "verify_target_session")]
    VerifyingTargetSession,
    /// 已核验通过，检查界面控件状态并准备执行单次续跑 (`READY_TO_RESUME`)。
    #[serde(alias = "inspect_ui_state", alias = "find_continue_button")]
    ReadyToResume,
    /// 已发出单次 UIA 继续按钮点击或受控输入框提交 (`RESUME_SENT`)。
    #[serde(alias = "invoke_continue")]
    ResumeSent,
    /// 动作执行后等待 5–30 秒通过 UIA 核实是否进入生成态 (`VERIFYING_GENERATION`)。
    #[serde(alias = "verify_generation", alias = "starting", alias = "resuming")]
    VerifyingGeneration,
    /// UIA 已确认进入生成状态，任务运行中 (`RUNNING`)。
    Running,
    /// 临时网络错误有限退避等待（1/3/5 分钟，最多 3 次）(`RETRY_WAIT`)。
    #[serde(alias = "waiting_for_writer_release", alias = "lock_status_unknown")]
    RetryWait,
    /// UIA 识别到生成结束，已确认完成 (`COMPLETED`)。
    #[serde(alias = "resumed")]
    Completed,
    /// 目标桌面应用已自行继续生成，已跳过 (`ALREADY_RESUMED_BY_CLIENT`)。
    AlreadyResumedByClient,
    /// 检测到系统处于锁屏状态，等待用户手动解锁 (`WAITING_FOR_UNLOCK`)。
    WaitingForUnlock,
    /// 暂时未找到目标应用窗口（保留任务并有限只读复查）(`TARGET_NOT_FOUND`)。
    TargetNotFound,
    /// 暂时无法唯一确认目标会话（保留任务、禁止发送，有限只读复查后转入 WAITING_FOR_USER）(`TARGET_UNVERIFIED`)。
    TargetUnverified,
    /// 达到复查上限或需用户手动选择/绑定目标会话 (`WAITING_FOR_USER`，兼容历史 `manual_intervention` / `manual_only`)。
    #[serde(alias = "manual_intervention", alias = "manual_only")]
    WaitingForUser,
    /// 目标应用界面未向 Windows UIA 暴露可用控件树 (`UIA_UNSUPPORTED`)。
    UiaUnsupported,
    /// UIA 状态检测或生成验证超时 (`UIA_TIMEOUT`)。
    UiaTimeout,
    /// 不可自动恢复的续跑失败 (`RESUME_FAILED`)。
    #[serde(alias = "failed")]
    ResumeFailed,
    /// 用户主动取消 (`CANCELLED`)。
    #[serde(alias = "cancelled")]
    Canceled,
}

impl ResumeStatus {
    /// 是否仍处于待处理/调度/复查/执行中（非终态，保留队列可见性）。
    pub fn is_pending(self) -> bool {
        matches!(
            self,
            Self::WaitingReset
                | Self::SystemResume
                | Self::WaitingForDisplay
                | Self::FindingApplication
                | Self::SearchingTargetSession
                | Self::SwitchingTargetSession
                | Self::VerifyingTargetSession
                | Self::ReadyToResume
                | Self::ResumeSent
                | Self::VerifyingGeneration
                | Self::Running
                | Self::RetryWait
                | Self::WaitingForUnlock
                | Self::TargetNotFound
                | Self::TargetUnverified
        )
    }

    /// 是否处于需要用户关注、手动绑定或复查确认的状态（但绝不删除原待恢复任务）。
    pub fn is_attention_state(self) -> bool {
        matches!(
            self,
            Self::WaitingForUnlock
                | Self::TargetNotFound
                | Self::TargetUnverified
                | Self::WaitingForUser
                | Self::UiaUnsupported
                | Self::UiaTimeout
                | Self::ResumeFailed
        )
    }

    /// 是否属于需要红灯告警的失败/等待用户介入态（短暂未确认的有限复查期间优先黄灯提醒）。
    pub fn is_hard_attention(self) -> bool {
        matches!(
            self,
            Self::WaitingForUser | Self::UiaUnsupported | Self::UiaTimeout | Self::ResumeFailed
        )
    }

    /// 是否正在主动执行 UIA 续跑流程（此时应维持 `RESUME_KEEP_AWAKE`）。
    pub fn is_active_execution(self) -> bool {
        matches!(
            self,
            Self::SystemResume
                | Self::WaitingForDisplay
                | Self::FindingApplication
                | Self::SearchingTargetSession
                | Self::SwitchingTargetSession
                | Self::VerifyingTargetSession
                | Self::ReadyToResume
                | Self::ResumeSent
                | Self::VerifyingGeneration
                | Self::Running
        )
    }

    /// 是否处于需要临时显示器保持开启的 UIA 界面交互窗口。
    pub fn needs_temp_display(self) -> bool {
        matches!(
            self,
            Self::WaitingForDisplay
                | Self::FindingApplication
                | Self::SearchingTargetSession
                | Self::SwitchingTargetSession
                | Self::VerifyingTargetSession
                | Self::ReadyToResume
                | Self::ResumeSent
                | Self::VerifyingGeneration
        )
    }

    /// 是否处于等待调度/解锁/有限只读复查的可推进状态。
    pub fn is_waiting_trigger(self) -> bool {
        matches!(
            self,
            Self::WaitingReset
                | Self::SystemResume
                | Self::WaitingForUnlock
                | Self::TargetNotFound
                | Self::TargetUnverified
                | Self::RetryWait
        )
    }

    /// 规范化英文状态码（用于日志与诊断）。
    pub fn code_str(self) -> &'static str {
        match self {
            Self::WaitingReset => "WAITING_FOR_RESET",
            Self::SystemResume => "SYSTEM_RESUME",
            Self::WaitingForDisplay => "WAITING_FOR_DISPLAY",
            Self::FindingApplication => "FINDING_APPLICATION",
            Self::SearchingTargetSession => "SEARCHING_TARGET_SESSION",
            Self::SwitchingTargetSession => "SWITCHING_TARGET_SESSION",
            Self::VerifyingTargetSession => "VERIFYING_TARGET_SESSION",
            Self::ReadyToResume => "READY_TO_RESUME",
            Self::ResumeSent => "RESUME_SENT",
            Self::VerifyingGeneration => "VERIFYING_GENERATION",
            Self::Running => "RUNNING",
            Self::RetryWait => "RETRY_WAIT",
            Self::Completed => "COMPLETED",
            Self::AlreadyResumedByClient => "ALREADY_RESUMED_BY_CLIENT",
            Self::WaitingForUnlock => "WAITING_FOR_UNLOCK",
            Self::TargetNotFound => "TARGET_NOT_FOUND",
            Self::TargetUnverified => "TARGET_UNVERIFIED",
            Self::WaitingForUser => "WAITING_FOR_USER",
            Self::UiaUnsupported => "UIA_UNSUPPORTED",
            Self::UiaTimeout => "UIA_TIMEOUT",
            Self::ResumeFailed => "RESUME_FAILED",
            Self::Canceled => "CANCELLED",
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::WaitingReset => "等待额度恢复",
            Self::SystemResume => "唤醒后系统稳定等待",
            Self::WaitingForDisplay => "等待显示器就绪",
            Self::FindingApplication => "定位目标应用窗口",
            Self::SearchingTargetSession => "正在搜索目标会话",
            Self::SwitchingTargetSession => "正在切换至目标会话",
            Self::VerifyingTargetSession => "核验目标会话身份",
            Self::ReadyToResume => "已就绪，准备续跑",
            Self::ResumeSent => "已发送续跑指令",
            Self::VerifyingGeneration => "验证是否进入生成中",
            Self::Running => "UIA 自动续跑运行中",
            Self::RetryWait => "等待有限网络重试",
            Self::Completed => "已完成",
            Self::AlreadyResumedByClient => "原应用已继续（已跳过）",
            Self::WaitingForUnlock => "等待用户解锁桌面",
            Self::TargetNotFound => "暂未找到应用窗口（复查中）",
            Self::TargetUnverified => "暂未确认目标会话（复查中）",
            Self::WaitingForUser => "等待用户绑定或手动继续",
            Self::UiaUnsupported => "界面不支持 UIA（需手动）",
            Self::UiaTimeout => "UIA 续跑确认超时",
            Self::ResumeFailed => "自动续跑失败",
            Self::Canceled => "已取消",
        }
    }
}

/// 持久化保存的待续跑记录（仅保存必要上下文，不存任何 Token/Cookie/私钥）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingResume {
    pub id: String,
    pub client: ResumeClientKind,
    /// 运行模式标识：模式 A (Desktop 交互模式) vs 模式 B (CLI 无人值守模式)。
    #[serde(default)]
    pub execution_mode: CodexExecutionMode,
    /// Thread ID / Conversation ID（原会话 ID，绝不因 Fork 覆盖）。
    pub session_id: String,
    pub task_id: String,
    pub cwd: String,
    pub interrupted_at: f64,
    pub reason: String,
    pub quota_reset_at: Option<f64>,
    pub reset_time_source: ResetTimeSource,
    #[serde(default)]
    pub quota_window_kind: QuotaWindowKind,
    pub minimal_context: String,
    /// 原会话沙箱策略（如 read-only / workspace-write / managed），恢复时只保持或更严，绝不提权。
    pub sandbox_policy: Option<String>,
    /// 原会话审批策略（如 on-request / never），绝不擅自放宽。
    pub approval_mode: Option<String>,
    pub model: Option<String>,
    /// 探测到的 Codex CLI 版本（例如 `codex-cli 0.171.0-alpha.13.2`）。
    #[serde(default)]
    pub codex_cli_version: Option<String>,
    /// 通用/历史重试次数计数。
    pub retry_count: u32,
    pub max_retries: u32,
    /// 有限网络退避重试次数（严格按 1/3/5 分钟，上限 3 次）。
    #[serde(default)]
    pub network_retry_count: u32,
    /// 当前额度周期生成的随机 Jitter 延迟（秒，2-10 分钟，单周期持久化，重启/重试绝不重新生成）。
    #[serde(default)]
    pub jitter_delay_secs: Option<u64>,
    /// 与 `jitter_delay_secs` 对应的额度重置周期锚点（Unix 秒），仅当重置周期真正变化时才允许重新生成 Jitter。
    #[serde(default)]
    pub jitter_cycle_anchor: Option<i64>,
    /// Windows 唤醒后的稳定保护截止时间（30-60 秒）。
    #[serde(default)]
    pub wake_stabilize_until: Option<f64>,
    pub next_attempt_at: f64,
    pub status: ResumeStatus,
    pub can_auto_resume: bool,
    pub scheduler_task_name: Option<String>,
    /// 识别到的原会话锁持有者（例如 Codex Desktop 的 `codex.exe app-server` PID）。
    #[serde(default)]
    pub app_server_pid: Option<i32>,
    /// 原锁持有者的进程创建时间指纹（防止 PID 退出后被无关进程复用导致误认）。
    #[serde(default)]
    pub app_server_identity: Option<String>,
    /// 当前由 Agent Awake 拉起的续跑 CLI PID。
    #[serde(default)]
    pub cli_pid: Option<i32>,
    /// Fork 回退次数（严格最多 1 次）。
    #[serde(default)]
    pub fork_count: u32,
    /// 是否已经尝试过受控 Fork 回退（防重复分叉保护，单次任务最多允许 1 次）。
    #[serde(default)]
    pub fork_attempted: bool,
    /// 若发生受控 Fork，永久保留被分叉的原父会话 Thread ID。
    #[serde(default)]
    pub parent_session_id: Option<String>,
    /// 若发生受控 Fork，记录派生出的新 Thread ID。
    #[serde(default)]
    pub forked_session_id: Option<String>,
    /// 命中桌面端持锁后的低频复查次数（自动唤醒场景最多复查 1 次即回退 exec fork）。
    #[serde(default)]
    pub lock_recheck_count: u32,
    /// 本次是否由用户手动点击「立即尝试恢复」触发（桌面端占锁时跳过等待直接受控 Fork）。
    #[serde(default)]
    pub manual_retry_requested: bool,
    /// 本轮正在执行的子进程是否为受控 `codex exec fork`。
    #[serde(default)]
    pub current_run_is_fork: bool,
    /// stdout JSONL 完整日志路径。
    #[serde(default)]
    pub stdout_log_path: Option<String>,
    /// stderr 完整日志路径。
    #[serde(default)]
    pub stderr_log_path: Option<String>,
    /// 最近一次成功结构化事件描述（例如 `thread.started` / `turn.started` / `turn.completed`）。
    #[serde(default)]
    pub last_success_event: Option<String>,
    /// 任务真正确认完成的时间戳。
    #[serde(default)]
    pub completed_at: Option<f64>,
    /// 最近一次错误分类。
    #[serde(default)]
    pub last_error_class: Option<ResumeErrorClass>,
    pub last_error: Option<String>,
    /// 已完成步骤检查点（用于幂等核查与受控 Fork 交接）。
    #[serde(default)]
    pub checkpoint_completed_steps: Vec<String>,
    /// 未完成步骤检查点。
    #[serde(default)]
    pub checkpoint_pending_steps: Vec<String>,
    /// 若任务可能产生重复外部副作用，强制要求人工批准。
    #[serde(default)]
    pub requires_manual_fork_approval: bool,
    /// 目标桌面应用进程可执行文件路径（UIA 进程身份验证，如 OpenAI.Codex 的 ChatGPT.exe 或 Antigravity.exe）。
    #[serde(default)]
    pub target_app_path: Option<String>,
    /// 最近观察到的目标顶层窗口标题提示（仅作辅助线索，恢复时必须重新定位与多重校验）。
    #[serde(default)]
    pub target_window_title: Option<String>,
    /// 目标会话标题（用于防止发错对话的强校验）。
    #[serde(default)]
    pub target_session_title: Option<String>,
    /// 任务标识或关键词指纹（如项目目录名 / 用户任务标识）。
    #[serde(default)]
    pub target_task_fingerprint: Option<String>,
    /// 额外可验证关键词列表（用于在目标会话消息区域或标题中交叉校验）。
    #[serde(default)]
    pub target_keywords: Vec<String>,
    /// 上次成功观察到的 UIA 界面状态摘要。
    #[serde(default)]
    pub last_observed_ui_state: Option<String>,
    /// 本周期是否已发出过一次 UIA 继续/输入动作（硬防重复发送护栏：绝不重复点击或重发“继续”）。
    #[serde(default)]
    pub uia_action_dispatched: bool,
    /// 本周期发出 UIA 动作的时间戳（用于 5–30 秒生成验证超时判断）。
    #[serde(default)]
    pub uia_dispatched_at: Option<f64>,
    /// 最近一次状态转换时间戳（用于每状态超时保护）。
    #[serde(default)]
    pub uia_last_transition_at: Option<f64>,
    /// 所属项目名称（从 Codex `projects`/`project_roots`、全局状态或工作目录提取）。
    #[serde(default)]
    pub target_project_name: Option<String>,
    /// 可用于交叉核验的历史任务消息指纹（脱敏短句，不含敏感凭据）。
    #[serde(default)]
    pub target_message_fingerprints: Vec<String>,
    /// 最后一次确认任务运行的时间戳。
    #[serde(default)]
    pub last_active_at: Option<f64>,
    /// 暂时未找到或暂未确认目标会话时的有限本地只读 UIA 复查次数（达上限后进入 `WAITING_FOR_USER`）。
    #[serde(default)]
    pub uia_recheck_count: u32,
    /// 用户是否已手动确认并绑定当前打开的目标会话。
    #[serde(default)]
    pub manual_binding_confirmed: bool,
    /// 手动绑定时确认的当前会话标题。
    #[serde(default)]
    pub bound_session_title: Option<String>,
    /// 最近一次四态身份核验与会话导航诊断摘要（供详情弹窗与日志展示）。
    #[serde(default)]
    pub last_verification_summary: Option<String>,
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
    /// 唯一权威电源生效状态（主界面、右上角徽章、托盘图标与 Tooltip 全部从此字段派生）。
    #[serde(default)]
    pub effective_power_state: EffectivePowerState,
    /// 最近一次 Windows 电源请求失败详情（含 Win32 错误码）。
    #[serde(default)]
    pub power_request_error: Option<String>,
    pub preventing_sleep: bool,
    pub prevent_reason: String,
    pub power_paused: bool,
    /// 临时保持唤醒开始时间戳（Unix 秒）。
    #[serde(default)]
    pub temp_hold_started_at: Option<f64>,
    /// 临时保持唤醒绝对到期时间戳（Unix 秒，与 `manual_hold_until` 保持同步）。
    pub manual_hold_until: Option<f64>,
    pub tray_color: TrayColor,
    pub total_active_tasks: usize,
    pub codex: AgentSummary,
    pub antigravity: AgentSummary,
    pub detection_sources: Vec<String>,
    pub tasks: Vec<TaskRecord>,
    pub auto_resume_enabled: bool,
    #[serde(default)]
    pub allow_desktop_lock_fork: bool,
    pub quota_wait_mode: QuotaWaitMode,
    #[serde(default)]
    pub codex_execution_mode: CodexExecutionMode,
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
    SetDesktopLockFork,
    SetQuotaWaitMode,
    SetCodexExecutionMode,
    CancelPendingResumes,
    CancelSingleResume,
    RetryResumeNow,
    LocateTargetSession,
    InspectCurrentSession,
    BindCurrentSession,
    CreateManualResume,
    TriggerResumeTick,
    ClearLogs,
    UiaAudit,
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
    #[serde(default)]
    pub quota_window_kind: Option<QuotaWindowKind>,
    pub error_message: Option<String>,
    pub fully_idle: Option<bool>,
    pub model: Option<String>,
    pub client_kind: Option<ResumeClientKind>,
    #[serde(default)]
    pub execution_mode: Option<CodexExecutionMode>,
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
    pub codex_execution_mode: Option<CodexExecutionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_resume: Option<ManualResumeDraft>,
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
            codex_execution_mode: None,
            detail: None,
            manual_resume: None,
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

/// 格式化为本地时间输入字符串 `YYYY-MM-DD HH:MM`（用于定时弹窗预填与快捷按钮）。
pub fn format_local_hm_input(seconds: f64) -> String {
    let whole = seconds.floor() as i64;
    match chrono::DateTime::from_timestamp(whole, 0) {
        Some(utc) => utc
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
        None => String::new(),
    }
}

/// 解析用户自定义的定时唤醒与恢复启动时间。
/// 支持：
/// - 相对时间：`+30m` / `30m` / `30min` / `30分钟` / `+2h` / `2h` / `1.5h` / `2小时`
/// - 当日/次日时刻：`HH:MM` / `HH:MM:SS`（若今日已过，自动顺延至明日同一时刻）
/// - 完整日期时刻：`YYYY-MM-DD HH:MM` / `YYYY-MM-DD HH:MM:SS` / `YYYY/MM/DD HH:MM` / `YYYY/MM/DD HH:MM:SS`
///
/// 校验范围：必须晚于当前时间 5 秒以上，且不超过未来 7 天。
pub fn parse_user_schedule_time(raw: &str, now_ts: f64) -> std::result::Result<f64, String> {
    use chrono::{DateTime, Duration, Local, NaiveDateTime, NaiveTime, TimeZone};

    let s = raw.trim();
    if s.is_empty() {
        return Err("请输入启动时间（如 2026-12-27 08:30、08:30 或 +30m）。".to_string());
    }

    let max_horizon = 7.0 * 86_400.0;
    let check_bounds = |target: f64| -> std::result::Result<f64, String> {
        if !target.is_finite() || target <= now_ts + 5.0 {
            return Err("启动时间必须晚于当前时间（至少 5 秒后）。".to_string());
        }
        if target > now_ts + max_horizon {
            return Err("启动时间超出上限：最多支持提前 7 天创建定时唤醒任务。".to_string());
        }
        Ok(target)
    };

    // 1. 相对时间解析（允许前导 '+'）
    let rel_raw = s.strip_prefix('+').unwrap_or(s).trim();
    let rel_lower = rel_raw.to_ascii_lowercase();
    let rel_secs = if let Some(num_str) = rel_lower
        .strip_suffix("分钟")
        .or_else(|| rel_lower.strip_suffix("min"))
        .or_else(|| rel_lower.strip_suffix('m'))
    {
        num_str
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v * 60.0)
    } else if let Some(num_str) = rel_lower
        .strip_suffix("小时")
        .or_else(|| rel_lower.strip_suffix('h'))
    {
        num_str
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v * 3600.0)
    } else {
        None
    };

    if let Some(secs) = rel_secs {
        return check_bounds((now_ts + secs).floor());
    }

    let now_utc = DateTime::from_timestamp(now_ts.floor() as i64, 0)
        .ok_or_else(|| "当前系统时间无效。".to_string())?;
    let now_local = now_utc.with_timezone(&Local);

    // 2. 纯时刻 HH:MM / HH:MM:SS（过时自动顺延次日）
    for fmt in ["%H:%M", "%H:%M:%S"] {
        if let Ok(nt) = NaiveTime::parse_from_str(s, fmt) {
            let today_ndt = now_local.date_naive().and_time(nt);
            let mut target_dt = Local
                .from_local_datetime(&today_ndt)
                .single()
                .or_else(|| Local.from_local_datetime(&today_ndt).earliest())
                .ok_or_else(|| "无法解析本地时刻（可能处于夏令时切换边界）。".to_string())?;
            if (target_dt.timestamp() as f64) <= now_ts + 5.0 {
                let next_day = now_local.date_naive() + Duration::days(1);
                let next_ndt = next_day.and_time(nt);
                target_dt = Local
                    .from_local_datetime(&next_ndt)
                    .single()
                    .or_else(|| Local.from_local_datetime(&next_ndt).earliest())
                    .ok_or_else(|| "无法解析次日本地时刻。".to_string())?;
            }
            return check_bounds(target_dt.timestamp() as f64);
        }
    }

    // 3. 完整日期时刻 YYYY-MM-DD HH:MM[:SS] 或 YYYY/MM/DD HH:MM[:SS]
    let normalized = s.replace('T', " ");
    for fmt in [
        "%Y-%m-%d %H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y/%m/%d %H:%M",
        "%Y/%m/%d %H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(&normalized, fmt) {
            let target_dt = Local
                .from_local_datetime(&ndt)
                .single()
                .or_else(|| Local.from_local_datetime(&ndt).earliest())
                .ok_or_else(|| "无法解析指定日期时刻（可能处于夏令时切换边界）。".to_string())?;
            return check_bounds(target_dt.timestamp() as f64);
        }
    }

    Err(
        "时间格式无效：请输入 YYYY-MM-DD HH:MM、HH:MM（过时顺延次日），或相对时间如 +30m / +2h / 45分钟。"
            .to_string(),
    )
}

pub fn parse_rfc3339(text: &str) -> Option<f64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(text).ok()?;
    Some(parsed.timestamp() as f64 + f64::from(parsed.timestamp_subsec_nanos()) / 1e9)
}

/// 原子写入文件（先写临时文件并 fsync 刷盘，再通过原子替换防突然断电损坏）。
pub fn write_atomically(path: &std::path::Path, data: &[u8]) -> AppResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}-{}", std::process::id(), new_id()));
    let tmp = std::path::PathBuf::from(tmp);
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let src_w: Vec<u16> = tmp.as_os_str().encode_wide().chain([0]).collect();
        let dst_w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let ok = unsafe {
            MoveFileExW(
                src_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        let _ = std::fs::remove_file(&tmp);
        Err(err.into())
    }
    #[cfg(not(windows))]
    {
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err.into());
        }
        Ok(())
    }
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
