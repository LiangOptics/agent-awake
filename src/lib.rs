//! Agent Awake 核心库。

pub mod antigravity_monitor;
pub mod app_state;
pub mod codex_monitor;
pub mod commands;
pub mod config;
pub mod hooks;
pub mod ipc;
pub mod mcp;
pub mod models;
#[cfg(windows)]
pub mod platform_win;
pub mod power;
pub mod registry;
pub mod resume;
pub mod scheduler;
pub mod signal;
pub mod system;
#[cfg(windows)]
pub mod ui;
pub mod uia;
#[cfg(windows)]
pub mod win_ui;
