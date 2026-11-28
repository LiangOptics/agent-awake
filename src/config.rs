//! 配置持久化与自动轮转日志管理。

use crate::models::{now, write_atomically, AppResult, QuotaWaitMode};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// 所有时间与策略参数均可通过 `%LOCALAPPDATA%\AgentAwake\config.json` 配置。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// 可靠结束事件后的延迟复核窗口（秒），默认 30 秒。
    pub finish_grace_secs: u64,
    /// 仅启发式信号推断结束时的观察窗口（秒），默认 120 秒。
    pub heuristic_idle_grace_secs: u64,
    /// 已确认运行任务短时间失去信号时的有限保守保护时长（秒），默认 180 秒。
    pub signal_loss_hold_secs: u64,
    /// 等待用户确认时的默认保活超时（秒），默认 1800 秒（30 分钟）。0 表示无限等待。
    pub approval_wait_timeout_secs: u64,
    /// 是否启用额度恢复自动续跑。
    pub auto_resume_enabled: bool,
    /// 额度等待期间的睡眠策略（默认模式 A：节能模式）。
    pub quota_wait_mode: QuotaWaitMode,
    /// 无法解析真实额度恢复时间时的默认重试间隔（秒），默认 900 秒（15 分钟）。
    pub fallback_retry_interval_secs: u64,
    /// 到达重置时间后的安全缓冲（秒），避免因时钟偏差过早重试。
    pub reset_safety_buffer_secs: u64,
    /// 单任务最大自动续跑重试次数。
    pub max_resume_retries: u32,
    /// 是否允许通过只读 ChatGPT 额度接口核查 Codex 重置时间（仅在遇到额度耗尽时按需调用，不轮询）。
    pub allow_codex_account_quota_check: bool,
    /// 是否启用 Windows 原生通知。
    pub notifications_enabled: bool,
    /// 可选：手动指定 codex.exe 路径。
    pub codex_cli_path: Option<String>,
    /// 可选：手动指定 agy.exe 路径。
    pub agy_cli_path: Option<String>,
    /// 后台状态扫描周期（毫秒），默认 2000ms（事件驱动为主，低频增量校核为辅）。
    pub monitor_poll_interval_ms: u64,
    /// 日志文件单文件最大字节数（默认 2 MiB）。
    pub log_max_bytes: u64,
    /// 日志轮转保留文件数（默认 3）。
    pub log_keep_files: usize,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            finish_grace_secs: 30,
            heuristic_idle_grace_secs: 120,
            signal_loss_hold_secs: 180,
            approval_wait_timeout_secs: 1800,
            auto_resume_enabled: true,
            quota_wait_mode: QuotaWaitMode::EnergySaving,
            fallback_retry_interval_secs: 900,
            reset_safety_buffer_secs: 20,
            max_resume_retries: 5,
            allow_codex_account_quota_check: true,
            notifications_enabled: true,
            codex_cli_path: None,
            agy_cli_path: None,
            monitor_poll_interval_ms: 2000,
            log_max_bytes: 2 * 1024 * 1024,
            log_keep_files: 3,
        }
    }
}

/// 数据根目录（支持通过 `AGENT_AWAKE_DATA_DIR` 环境变量覆盖以便隔离测试）。
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("AGENT_AWAKE_DATA_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("AgentAwake")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn pending_resumes_path() -> PathBuf {
    data_dir().join("pending_resumes.json")
}

pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

pub fn log_file_path() -> PathBuf {
    log_dir().join("agent-awake.log")
}

impl AppConfig {
    pub fn load() -> Self {
        Self::load_from(&config_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(bytes) = fs::read(path) else {
            return Self::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub fn save(&self) -> AppResult<()> {
        self.save_to(&config_path())
    }

    pub fn save_to(&self, path: &Path) -> AppResult<()> {
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| crate::models::AppError::msg(e.to_string()))?;
        write_atomically(path, format!("{text}\n").as_bytes())
    }
}

/// 轻量级线程安全自动轮转日志器（限制磁盘容量）。
pub struct RotatingLogger {
    path: PathBuf,
    max_bytes: u64,
    keep_files: usize,
}

static LOGGER: OnceLock<Mutex<RotatingLogger>> = OnceLock::new();

pub fn init_logger(max_bytes: u64, keep_files: usize) {
    let _ = LOGGER.set(Mutex::new(RotatingLogger {
        path: log_file_path(),
        max_bytes: max_bytes.max(64 * 1024),
        keep_files: keep_files.clamp(1, 10),
    }));
}

pub fn log_line(level: &str, module: &str, message: &str) {
    if cfg!(test) {
        return;
    }
    let logger = LOGGER.get_or_init(|| {
        Mutex::new(RotatingLogger {
            path: log_file_path(),
            max_bytes: 2 * 1024 * 1024,
            keep_files: 3,
        })
    });
    if let Ok(guard) = logger.lock() {
        guard.write_entry(level, module, message);
    }
}

pub fn log_info(module: &str, message: &str) {
    log_line("INFO", module, message);
}

pub fn log_warn(module: &str, message: &str) {
    log_line("WARN", module, message);
}

pub fn log_error(module: &str, message: &str) {
    log_line("ERROR", module, message);
}

impl RotatingLogger {
    fn write_entry(&self, level: &str, module: &str, message: &str) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(meta) = fs::metadata(&self.path) {
            if meta.len() >= self.max_bytes {
                self.rotate();
            }
        }
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let ts = crate::models::format_local_time(now());
            let clean = message.replace(['\r', '\n'], " ");
            let _ = writeln!(file, "[{ts}] [{level}] [{module}] {clean}");
        }
    }

    fn rotate(&self) {
        for i in (1..=self.keep_files).rev() {
            let dst = rotated_path(&self.path, i);
            if i == self.keep_files {
                let _ = fs::remove_file(&dst);
            }
            if i > 1 {
                let src = rotated_path(&self.path, i - 1);
                if src.exists() {
                    let _ = fs::rename(&src, &dst);
                }
            }
        }
        let first = rotated_path(&self.path, 1);
        let _ = fs::rename(&self.path, &first);
    }
}

fn rotated_path(base: &Path, index: usize) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_defaults() {
        let dir = std::env::temp_dir().join(format!("agent-awake-cfg-{}", crate::models::new_id()));
        let path = dir.join("config.json");
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.finish_grace_secs, 30);
        assert_eq!(cfg.quota_wait_mode, QuotaWaitMode::EnergySaving);
        cfg.finish_grace_secs = 45;
        cfg.quota_wait_mode = QuotaWaitMode::ReliableResume;
        cfg.save_to(&path).unwrap();
        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded, cfg);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn logger_rotates_when_exceeding_cap() {
        let dir = std::env::temp_dir().join(format!("agent-awake-log-{}", crate::models::new_id()));
        let path = dir.join("test.log");
        let logger = RotatingLogger {
            path: path.clone(),
            max_bytes: 120,
            keep_files: 2,
        };
        for i in 0..10 {
            logger.write_entry(
                "INFO",
                "test",
                &format!("log message number {i} padding text"),
            );
        }
        assert!(path.exists());
        assert!(rotated_path(&path, 1).exists());
        let _ = fs::remove_dir_all(dir);
    }
}
