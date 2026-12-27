//! UI 层与守护进程之间的解耦命令通道与通知模型。
//! UI 只能发送 `UiAction` 指令，不得直接操作核心业务状态机。

use crate::config::log_file_path;
use crate::models::QuotaWaitMode;

/// 托盘/窗口向主守护进程发出的用户指令。
#[derive(Clone, Debug)]
pub enum UiAction {
    TogglePauseGuard,
    SetManualHold(Option<f64>),
    SetTempHoldHours(u32),
    ToggleAutoResume,
    CancelPendingResumes,
    CancelSingleResume(String),
    RetryResumeNow,
    RetrySingleResume(String),
    LocateTargetSession(String),
    BindCurrentSession(String),
    CreateManualResume(crate::models::ManualResumeDraft),
    SetQuotaWaitMode(QuotaWaitMode),
    ToggleAutostart,
    OpenLogFile,
    ClearLogs,
    PowerResumed,
    Exit,
}

/// 通知消息队列项。
#[derive(Clone, Debug)]
pub struct ToastMessage {
    pub title: String,
    pub body: String,
    pub level: ToastLevel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Warn,
    Error,
}

/// 统一的托盘/窗口共享命令 ID（新旧 UI 与系统托盘共用同一语义）。
pub const CMD_OPEN_STATUS: usize = 1001;
pub const CMD_HOLD_CUSTOM: usize = 1002;
pub const CMD_HOLD_CANCEL: usize = 1003;
pub const CMD_TOGGLE_PAUSE: usize = 1004;
pub const CMD_TOGGLE_AUTO_RESUME: usize = 1005;
pub const CMD_CANCEL_PENDING: usize = 1006;
pub const CMD_RETRY_NOW: usize = 1007;
pub const CMD_MODE_ENERGY: usize = 1008;
pub const CMD_MODE_RELIABLE: usize = 1009;
pub const CMD_TOGGLE_AUTOSTART: usize = 1010;
pub const CMD_OPEN_LOG: usize = 1011;
pub const CMD_EXIT: usize = 1012;
pub const CMD_TOGGLE_MODE_AB: usize = 1013;
pub const CMD_CLEAR_LOGS: usize = 1017;
pub const CMD_MANAGE_PENDING: usize = 1018;
pub const CMD_CREATE_RESUME: usize = 1019;

/// 安全打开日志文件（确保目录和文件存在，避免记事本报错）。
pub fn open_log_file_in_notepad() {
    let p = log_file_path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if !p.exists() {
        let _ = std::fs::write(&p, "");
    }
    let _ = std::process::Command::new("notepad.exe").arg(&p).spawn();
}
