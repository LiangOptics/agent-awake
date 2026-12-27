//! Windows UI Automation (UIA) 跨模块数据模型、四态身份核验报告、会话主动导航与可注入后端抽象。

use crate::models::{PendingResume, ResumeClientKind};
use serde::{Deserialize, Serialize};
use std::any::Any;

/// 交互桌面与锁屏检测结果（绝不绕过锁屏或自动输入密码）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionLockState {
    Unlocked { desktop_name: String },
    Locked { reason: String },
    Unknown { reason: String },
}

/// 控件逻辑边界框（仅用于区分左侧边栏区域与右侧主会话内容区，严禁用于坐标盲点）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiaRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl UiaRect {
    pub fn width(&self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(&self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn is_valid(&self) -> bool {
        self.width() > 0 && self.height() > 0
    }
}

/// UIA 控件类型精简枚举（对应 Windows UIA ControlTypeId）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiaControlType {
    Window,
    Document,
    ComboBox,
    Edit,
    Button,
    Text,
    List,
    ListItem,
    Tree,
    TreeItem,
    TabItem,
    Hyperlink,
    Group,
    Pane,
    Custom,
    Other(i32),
}

impl UiaControlType {
    pub fn from_id(id: i32) -> Self {
        match id {
            50032 => Self::Window,
            50030 => Self::Document,
            50003 => Self::ComboBox,
            50004 => Self::Edit,
            50000 => Self::Button,
            50020 => Self::Text,
            50008 => Self::List,
            50007 => Self::ListItem,
            50023 => Self::Tree,
            50024 => Self::TreeItem,
            50019 => Self::TabItem,
            50005 => Self::Hyperlink,
            50026 => Self::Group,
            50033 => Self::Pane,
            50025 => Self::Custom,
            other => Self::Other(other),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Window => "Window",
            Self::Document => "Document",
            Self::ComboBox => "ComboBox",
            Self::Edit => "Edit",
            Self::Button => "Button",
            Self::Text => "Text",
            Self::List => "List",
            Self::ListItem => "ListItem",
            Self::Tree => "Tree",
            Self::TreeItem => "TreeItem",
            Self::TabItem => "TabItem",
            Self::Hyperlink => "Hyperlink",
            Self::Group => "Group",
            Self::Pane => "Pane",
            Self::Custom => "Custom",
            Self::Other(_) => "Other",
        }
    }
}

/// UIA 控件节点只读快照（支持 Invoke / Value / Text / SelectionItem / ExpandCollapse / ScrollItem / Legacy）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiaNodeInfo {
    /// 本次快照内的唯一逻辑句柄路径（用于回溯定位真实 COM 元素）。
    pub node_id: String,
    pub depth: usize,
    pub control_type: UiaControlType,
    pub name: String,
    pub automation_id: String,
    pub class_name: String,
    pub aria_role: String,
    pub value: Option<String>,
    pub is_enabled: bool,
    pub is_offscreen: bool,
    pub has_invoke: bool,
    pub has_value: bool,
    pub value_read_only: bool,
    pub has_text: bool,
    pub has_legacy: bool,
    #[serde(default)]
    pub has_selection_item: bool,
    #[serde(default)]
    pub is_selected: bool,
    #[serde(default)]
    pub has_expand_collapse: bool,
    #[serde(default)]
    pub is_expanded: Option<bool>,
    #[serde(default)]
    pub has_scroll_item: bool,
    #[serde(default)]
    pub bounds: UiaRect,
}

impl UiaNodeInfo {
    pub fn is_visible_and_enabled(&self) -> bool {
        self.is_enabled && !self.is_offscreen
    }
}

/// 顶层桌面窗口及其 UIA 控件树快照（含完整应用包身份与进程创建时间指纹）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiaWindowSnapshot {
    pub hwnd: isize,
    pub process_id: u32,
    #[serde(default)]
    pub process_creation_time: Option<String>,
    pub process_name: String,
    pub executable_path: String,
    /// Windows AppX/MSIX 包族名称（例如 `OpenAI.Codex_2p2nqsd0c76g0` vs 普通 `OpenAI.ChatGPT-Desktop_...`）。
    #[serde(default)]
    pub package_family_name: Option<String>,
    pub window_title: String,
    pub class_name: String,
    #[serde(default)]
    pub bounds: UiaRect,
    pub is_minimized: bool,
    /// Electron / Chromium 是否向 Windows UIA 暴露了内容控件树。
    pub accessibility_tree_exposed: bool,
    pub nodes: Vec<UiaNodeInfo>,
}

/// 目标会话匹配元数据（防发错对话的多重凭证）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetSessionSpec {
    pub client: Option<ResumeClientKind>,
    pub app_path: Option<String>,
    pub window_title_hint: Option<String>,
    pub session_title: Option<String>,
    pub bound_session_title: Option<String>,
    pub project_name: Option<String>,
    pub cwd: Option<String>,
    pub thread_id: Option<String>,
    pub task_fingerprint: Option<String>,
    pub keywords: Vec<String>,
    pub message_fingerprints: Vec<String>,
    pub manual_binding_confirmed: bool,
}

impl TargetSessionSpec {
    pub fn from_pending(rec: &PendingResume) -> Self {
        let mut keywords = rec.target_keywords.clone();
        if let Some(fp) = &rec.target_task_fingerprint {
            if !fp.trim().is_empty() && !keywords.iter().any(|k| k.eq_ignore_ascii_case(fp)) {
                keywords.push(fp.clone());
            }
        }
        let folder = rec
            .cwd
            .trim_end_matches(['\\', '/'])
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .trim();
        if folder.len() >= 2 && !keywords.iter().any(|k| k.eq_ignore_ascii_case(folder)) {
            keywords.push(folder.to_string());
        }
        let project_name = rec
            .target_project_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!folder.is_empty()).then(|| folder.to_string()));
        let session_title = rec
            .bound_session_title
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                rec.target_session_title
                    .clone()
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                let ctx = rec.minimal_context.trim();
                (!ctx.is_empty()).then(|| ctx.to_string())
            });
        Self {
            client: Some(rec.client),
            app_path: rec.target_app_path.clone(),
            window_title_hint: rec.target_window_title.clone(),
            session_title,
            bound_session_title: rec.bound_session_title.clone(),
            project_name,
            cwd: (!rec.cwd.trim().is_empty()).then(|| rec.cwd.clone()),
            thread_id: {
                let tid = rec.session_id.trim();
                (!tid.is_empty() && !tid.starts_with("manual-")).then(|| tid.to_string())
            },
            task_fingerprint: rec
                .target_task_fingerprint
                .clone()
                .or_else(|| (!folder.is_empty()).then(|| folder.to_string())),
            keywords,
            message_fingerprints: rec.target_message_fingerprints.clone(),
            manual_binding_confirmed: rec.manual_binding_confirmed,
        }
    }

    /// 判断目标标题是否仅是旧版合成占位标题（如 `Codex · DemoRepo` 或 `Codex 会话 xxx`）。
    pub fn effective_real_title(&self) -> Option<&str> {
        let raw = self
            .bound_session_title
            .as_deref()
            .or(self.session_title.as_deref())?
            .trim();
        if raw.is_empty() {
            return None;
        }
        if is_synthetic_placeholder_title(raw) {
            return None;
        }
        Some(raw)
    }
}

pub fn is_synthetic_placeholder_title(title: &str) -> bool {
    let t = title.trim();
    t.starts_with("Codex 会话 ")
        || t.starts_with("Antigravity 会话 ")
        || t.starts_with("Codex · ")
        || t.starts_with("Antigravity · ")
        || t.eq_ignore_ascii_case("Codex")
        || t.eq_ignore_ascii_case("ChatGPT")
}

/// 四态字段核验语义（彻底区分“明确不匹配”与“界面未暴露该字段”）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldMatchState {
    Matched(String),
    Mismatched(String),
    Unavailable(String),
    Ambiguous(String),
}

impl FieldMatchState {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Matched(_) => "MATCHED",
            Self::Mismatched(_) => "MISMATCHED",
            Self::Unavailable(_) => "UNAVAILABLE",
            Self::Ambiguous(_) => "AMBIGUOUS",
        }
    }

    pub fn is_matched(&self) -> bool {
        matches!(self, Self::Matched(_))
    }

    pub fn is_mismatched(&self) -> bool {
        matches!(self, Self::Mismatched(_))
    }

    pub fn is_ambiguous(&self) -> bool {
        matches!(self, Self::Ambiguous(_))
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::Matched(s) | Self::Mismatched(s) | Self::Unavailable(s) | Self::Ambiguous(s) => s,
        }
    }
}

/// 步骤一：独立的应用身份判定结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppIdentityVerdict {
    Confirmed { evidence: String },
    Rejected { reason: String },
}

/// 综合会话身份核验结论。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerificationVerdict {
    Verified { evidence: String },
    Mismatched { reason: String },
    Ambiguous { reason: String },
    InsufficientEvidence { reason: String },
}

/// 完整的单窗口会话四态核验诊断报告（每项字段独立留痕，任一关键字段 MISMATCHED 均硬禁止发送）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionVerificationReport {
    pub hwnd: isize,
    pub window_title: String,
    pub app_identity: FieldMatchState,
    pub thread_id: FieldMatchState,
    pub session_title: FieldMatchState,
    pub project_membership: FieldMatchState,
    pub message_fingerprint: FieldMatchState,
    pub observed_current_title: Option<String>,
    pub observed_project: Option<String>,
    pub thread_id_exposed: bool,
    pub verdict: VerificationVerdict,
}

impl SessionVerificationReport {
    pub fn is_verified(&self) -> bool {
        matches!(self.verdict, VerificationVerdict::Verified { .. })
    }

    pub fn summary_line(&self) -> String {
        format!(
            "HWND=0x{:X} (`{}`) | 应用={} | ThreadID={} | 标题={} (当前=`{}`) | 项目={} (当前=`{}`) | 消息指纹={} => {:?}",
            self.hwnd,
            self.window_title,
            self.app_identity.code(),
            self.thread_id.code(),
            self.session_title.code(),
            self.observed_current_title.as_deref().unwrap_or("未识别"),
            self.project_membership.code(),
            self.observed_project.as_deref().unwrap_or("未识别"),
            self.message_fingerprint.code(),
            match &self.verdict {
                VerificationVerdict::Verified { .. } => "VERIFIED",
                VerificationVerdict::Mismatched { .. } => "MISMATCHED",
                VerificationVerdict::Ambiguous { .. } => "AMBIGUOUS",
                VerificationVerdict::InsufficientEvidence { .. } => "UNVERIFIED",
            }
        )
    }
}

/// 从当前打开窗口只读提取的活动会话快照（供“绑定当前会话”弹窗展示与用户确认）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSessionCapture {
    pub hwnd: isize,
    pub process_name: String,
    pub executable_path: String,
    pub package_family_name: Option<String>,
    pub window_title: String,
    pub current_session_title: Option<String>,
    pub project_hint: Option<String>,
    pub message_fingerprints: Vec<String>,
    pub is_generating: bool,
}

/// 主动寻找与切换目标会话的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavigationOutcome {
    Switched {
        candidate_label: String,
        method: String,
        candidates_found: usize,
    },
    NotFound {
        candidates_checked: usize,
        reason: String,
    },
    Ambiguous {
        count: usize,
        labels: Vec<String>,
        reason: String,
    },
    Failed {
        reason: String,
    },
}

/// 针对已验证目标会话的界面状态检查结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiSessionInspection {
    pub is_generating: bool,
    pub stop_button_name: Option<String>,
    pub quota_notice_detected: bool,
    pub quota_notice_text: Option<String>,
    pub continue_button: Option<UiaNodeInfo>,
    pub input_box: Option<UiaNodeInfo>,
    pub input_box_text: Option<String>,
    pub input_box_text_known: bool,
    pub send_button: Option<UiaNodeInfo>,
    pub message_digest: String,
    pub summary: String,
}

/// UIA 动作执行方式（仅允许受控 UIA Invoke / ValuePattern / 剪贴板粘贴+单次 Enter）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiaActionResult {
    InvokedButton { button_name: String, method: String },
    SubmittedInput { method: String, text: String },
    DeferredUserActive { reason: String },
    Aborted { reason: String, needs_manual: bool },
    Failed { reason: String },
}

/// 单应用 UIA 控件树审计报告。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppUiaAuditReport {
    pub app_name: String,
    pub windows_found: usize,
    pub windows: Vec<WindowAuditSummary>,
    pub accessibility_exposed: bool,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WindowAuditSummary {
    pub pid: u32,
    pub process_name: String,
    pub executable_path: String,
    pub package_family_name: Option<String>,
    pub hwnd_hex: String,
    pub window_title: String,
    pub class_name: String,
    pub node_count: usize,
    pub accessibility_tree_exposed: bool,
    pub app_identity_verdict: String,
    pub current_session_title: Option<String>,
    pub sidebar_session_samples: Vec<String>,
    pub detected_buttons: Vec<String>,
    pub detected_continue_buttons: Vec<String>,
    pub detected_stop_buttons: Vec<String>,
    pub detected_inputs: Vec<String>,
    pub detected_search_boxes: Vec<String>,
    pub detected_quota_notices: Vec<String>,
    pub is_generating: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FullUiaAuditReport {
    pub audited_at: String,
    pub desktop_session_state: SessionLockState,
    pub codex: AppUiaAuditReport,
    pub antigravity: AppUiaAuditReport,
}

/// 可注入的底层 Windows UIA 后端接口（真实实现使用原生 COM IUIAutomation，测试使用 MockUiaBackend）。
pub trait UiaBackend: Send + Sync {
    /// 检查当前交互用户会话是否处于解锁状态（绝不绕过锁屏）。
    fn check_session_unlocked(&self) -> SessionLockState;

    /// 获取全局 UIA 操作互斥锁，防止 Codex 与 Antigravity 或并发操作互相抢占窗口、焦点与剪贴板。
    fn try_acquire_operation_guard(&self) -> Result<Box<dyn Any + Send>, String>;

    /// 检测用户当前是否正在主动键鼠操作（避免抢占用户焦点或打断输入）。
    fn is_user_actively_interacting(&self) -> bool {
        false
    }

    /// 枚举当前桌面下所有可能匹配目标应用的候选顶层窗口（绝不找到第一个就停止）。
    fn inspect_app_windows(
        &self,
        client: ResumeClientKind,
    ) -> Result<Vec<UiaWindowSnapshot>, String>;

    /// 若窗口最小化，通过 `IUIAutomationWindowPattern`（或受控恢复）将其恢复可见以供 UIA 操作。
    fn ensure_window_accessible(&self, hwnd: isize) -> Result<(), String>;

    /// 通过 `IUIAutomationInvokePattern`（或 `LegacyIAccessible::DoDefaultAction`）单次触发目标按钮。
    /// 严禁使用屏幕坐标盲点。
    fn invoke_button(&self, hwnd: isize, node: &UiaNodeInfo) -> Result<String, String>;

    /// 通过 `ScrollIntoView` + `SelectionItemPattern::Select` 或 `InvokePattern::Invoke` 选中/打开侧边栏会话项。
    fn select_or_invoke_node(&self, hwnd: isize, node: &UiaNodeInfo) -> Result<String, String>;

    /// 展开被折叠的侧边栏项目组或导航节点（`ExpandCollapsePattern::Expand` 或 `InvokePattern`）。
    fn expand_node(&self, hwnd: isize, node: &UiaNodeInfo) -> Result<String, String>;

    /// 向侧边栏会话搜索框写入搜索词（仅使用 `ValuePattern` / `LegacyIAccessible::SetValue`，不污染主聊天框）。
    fn enter_search_query(
        &self,
        hwnd: isize,
        search_node: &UiaNodeInfo,
        query: &str,
    ) -> Result<String, String>;

    /// 通过 `IUIAutomationValuePattern` / `TextPattern` 或受保护剪贴板粘贴写入文本，
    /// 聚焦输入框并复核前台焦点后发送单次 Enter。严禁覆盖已有内容或重复发送。
    fn submit_input_text(
        &self,
        hwnd: isize,
        input_node: &UiaNodeInfo,
        text: &str,
    ) -> Result<String, String>;
}
