//! Windows UI Automation (UIA) 跨模块数据模型、审计报告与可注入后端抽象。
//! 保持纯 Rust 零重型依赖，支持真实 Windows COM UIA 后端与隔离单元测试 Mock 后端。

use crate::models::{PendingResume, ResumeClientKind};
use serde::{Deserialize, Serialize};

/// 交互桌面与锁屏检测结果（绝不绕过锁屏或自动输入密码）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionLockState {
    Unlocked { desktop_name: String },
    Locked { reason: String },
    Unknown { reason: String },
}

/// UIA 控件类型精简枚举（对应 Windows UIA ControlTypeId）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiaControlType {
    Window,
    Document,
    Edit,
    Button,
    Text,
    List,
    ListItem,
    TabItem,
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
            50004 => Self::Edit,
            50000 => Self::Button,
            50020 => Self::Text,
            50008 => Self::List,
            50007 => Self::ListItem,
            50019 => Self::TabItem,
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
            Self::Edit => "Edit",
            Self::Button => "Button",
            Self::Text => "Text",
            Self::List => "List",
            Self::ListItem => "ListItem",
            Self::TabItem => "TabItem",
            Self::Group => "Group",
            Self::Pane => "Pane",
            Self::Custom => "Custom",
            Self::Other(_) => "Other",
        }
    }
}

/// UIA 控件节点只读快照（绝不依赖屏幕坐标盲点）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiaNodeInfo {
    /// 本次快照内的唯一逻辑句柄路径（用于回溯定位真实 COM 元素执行 Invoke/SetValue/Focus）。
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
}

impl UiaNodeInfo {
    pub fn is_visible_and_enabled(&self) -> bool {
        self.is_enabled && !self.is_offscreen
    }
}

/// 顶层桌面窗口及其 UIA 控件树快照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiaWindowSnapshot {
    pub hwnd: isize,
    pub process_id: u32,
    pub process_name: String,
    pub executable_path: String,
    pub window_title: String,
    pub class_name: String,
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
    pub thread_id: Option<String>,
    pub task_fingerprint: Option<String>,
    pub keywords: Vec<String>,
}

impl TargetSessionSpec {
    pub fn from_pending(rec: &PendingResume) -> Self {
        let mut keywords = rec.target_keywords.clone();
        if let Some(fp) = &rec.target_task_fingerprint {
            if !fp.trim().is_empty() && !keywords.contains(fp) {
                keywords.push(fp.clone());
            }
        }
        // 从工作目录提取项目名作为辅助关键词指纹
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
        let session_title = rec
            .target_session_title
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                let ctx = rec.minimal_context.trim();
                (!ctx.is_empty()).then(|| ctx.to_string())
            });
        Self {
            client: Some(rec.client),
            app_path: rec.target_app_path.clone(),
            window_title_hint: rec.target_window_title.clone(),
            session_title,
            thread_id: (!rec.session_id.trim().is_empty()).then(|| rec.session_id.clone()),
            task_fingerprint: rec
                .target_task_fingerprint
                .clone()
                .or_else(|| (!folder.is_empty()).then(|| folder.to_string())),
            keywords,
        }
    }
}

/// 目标窗口与会话校验结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetMatchOutcome {
    Matched {
        window: UiaWindowSnapshot,
        match_evidence: String,
    },
    TargetNotFound {
        reason: String,
    },
    TargetUnverified {
        reason: String,
    },
    UiaUnsupported {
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
    pub hwnd_hex: String,
    pub window_title: String,
    pub class_name: String,
    pub node_count: usize,
    pub accessibility_tree_exposed: bool,
    pub detected_session_titles: Vec<String>,
    pub detected_buttons: Vec<String>,
    pub detected_continue_buttons: Vec<String>,
    pub detected_stop_buttons: Vec<String>,
    pub detected_inputs: Vec<String>,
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

    /// 枚举当前桌面下所有匹配目标应用（Codex Desktop 或 Antigravity）的顶层窗口与 UIA 控件树快照。
    fn inspect_app_windows(
        &self,
        client: ResumeClientKind,
    ) -> Result<Vec<UiaWindowSnapshot>, String>;

    /// 若窗口最小化，通过 `IUIAutomationWindowPattern`（或受控恢复）将其恢复可见以供 UIA 操作。
    fn ensure_window_accessible(&self, hwnd: isize) -> Result<(), String>;

    /// 通过 `IUIAutomationInvokePattern`（或 `LegacyIAccessible::DoDefaultAction`）单次触发目标按钮。
    /// 严禁使用屏幕坐标盲点。
    fn invoke_button(&self, hwnd: isize, node: &UiaNodeInfo) -> Result<String, String>;

    /// 通过 `IUIAutomationValuePattern` / `TextPattern` 或受保护剪贴板粘贴写入文本，
    /// 聚焦输入框后发送单次 Enter。严禁覆盖已有内容或重复发送。
    fn submit_input_text(
        &self,
        hwnd: isize,
        input_node: &UiaNodeInfo,
        text: &str,
    ) -> Result<String, String>;
}
