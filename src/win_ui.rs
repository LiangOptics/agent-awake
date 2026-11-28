//! 向后兼容重导出层：保持 `agent_awake::win_ui::*` 对外 API 完全不变，
//! 实际实现已按职责解耦至 `app_state`、`commands`、`platform_win` 与 `ui`。

pub use crate::app_state::{format_status_text, SnapshotProvider};
pub use crate::commands::{ToastLevel, ToastMessage, UiAction};
pub use crate::platform_win::autostart;
pub use crate::ui::theme::ThemeKind;
pub use crate::ui::{run_tray_loop, run_tray_loop_with_options, UiLaunchOptions, UiMode};
