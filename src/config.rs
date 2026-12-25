//! 配置持久化与自动轮转日志管理。

use crate::models::{now, write_atomically, AppResult, CodexExecutionMode, QuotaWaitMode};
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
    /// 睡眠策略（默认节能睡眠；切换到保持唤醒后立即禁止系统睡眠，允许息屏）。
    pub quota_wait_mode: QuotaWaitMode,
    /// 运行模式（v0.2.1 统一为 Desktop UIA 自动续跑；保留字段并兼容旧配置迁移）。
    pub codex_execution_mode: CodexExecutionMode,
    /// 临时保持唤醒开始时间（Unix 秒，持久化用于重启恢复与诊断）。
    #[serde(default)]
    pub temp_hold_started_at: Option<f64>,
    /// 临时保持唤醒绝对到期时间（Unix 秒，重启后严格按绝对时间计算剩余时长，绝不重置）。
    #[serde(default)]
    pub temp_hold_until: Option<f64>,
    /// 开启临时保持唤醒前的睡眠策略（到期或提前取消后自动恢复）。
    #[serde(default)]
    pub temp_hold_prev_mode: Option<QuotaWaitMode>,
    /// 无法解析真实额度恢复时间时的默认重试间隔（秒），默认 900 秒（15 分钟）。
    pub fallback_retry_interval_secs: u64,
    /// 到达重置时间后的安全缓冲（秒），避免因时钟偏差过早重试。
    pub reset_safety_buffer_secs: u64,
    /// 额度重置后附加的随机 Jitter 最小延迟（秒，默认 120 秒 = 2 分钟）。
    pub quota_jitter_min_secs: u64,
    /// 额度重置后附加的随机 Jitter 最大延迟（秒，默认 600 秒 = 10 分钟）。
    pub quota_jitter_max_secs: u64,
    /// Windows 睡眠/休眠唤醒后的最小静置稳定时间（秒，默认 30 秒）。
    pub wake_stabilize_min_secs: u64,
    /// Windows 睡眠/休眠唤醒后的最大静置稳定时间（秒，默认 60 秒）。
    pub wake_stabilize_max_secs: u64,
    /// UIA 动作执行后验证生成状态的最大观察时间（秒，默认 25 秒，范围 5–30 秒）。
    pub startup_verify_timeout_secs: u64,
    /// 等待解锁或窗口就绪的低频复查间隔（秒，默认 15 秒）。
    pub writer_lock_poll_interval_secs: u64,
    /// 保留历史配置兼容字段（v0.2.1 不再使用 CLI / Fork）。
    pub desktop_lock_recheck_delay_secs: u64,
    /// 保留历史配置兼容字段（v0.2.1 强制关闭 Fork，不再使用）。
    pub allow_desktop_lock_fork: bool,
    /// 自动注册 Windows 唤醒计划任务的最大时间跨度保护（秒，默认 86400 = 24 小时；超过则疑似周限额，告警且不写数天后唤醒计划）。
    pub max_auto_wake_horizon_secs: u64,
    /// 保留历史配置兼容字段（v0.2.1 禁止自动 Fork）。
    pub allow_auto_fork: bool,
    /// 保留历史配置兼容字段（禁止强杀桌面端）。
    pub auto_takeover_desktop_sessions: bool,
    /// 临时网络错误最大退避重试次数（默认 3 次：1 / 3 / 5 分钟）。
    pub max_network_retries: u32,
    /// 单任务最大自动续跑重试次数。
    pub max_resume_retries: u32,
    /// 是否允许通过只读 ChatGPT 额度接口核查 Codex 重置时间（仅在遇到额度耗尽时按需调用，不轮询）。
    pub allow_codex_account_quota_check: bool,
    /// 是否启用 Windows 原生通知。
    pub notifications_enabled: bool,
    /// 可选：手动指定 codex.exe 路径（仅用于只读探测，不用于自动续跑）。
    pub codex_cli_path: Option<String>,
    /// 可选：手动指定 agy.exe 路径（仅用于只读探测，不用于自动续跑）。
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
            codex_execution_mode: CodexExecutionMode::DesktopUia,
            temp_hold_started_at: None,
            temp_hold_until: None,
            temp_hold_prev_mode: None,
            fallback_retry_interval_secs: 900,
            reset_safety_buffer_secs: 20,
            quota_jitter_min_secs: 120,
            quota_jitter_max_secs: 600,
            wake_stabilize_min_secs: 30,
            wake_stabilize_max_secs: 60,
            startup_verify_timeout_secs: 25,
            writer_lock_poll_interval_secs: 15,
            desktop_lock_recheck_delay_secs: 20,
            allow_desktop_lock_fork: false,
            max_auto_wake_horizon_secs: 86_400,
            allow_auto_fork: false,
            auto_takeover_desktop_sessions: false,
            max_network_retries: 3,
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
        let mut cfg: Self = serde_json::from_slice(&bytes).unwrap_or_default();
        // v0.2.1 兼容迁移：统一为 Desktop UIA 模式，彻底禁用 CLI 续跑与自动 Fork。
        cfg.codex_execution_mode = CodexExecutionMode::DesktopUia;
        cfg.allow_desktop_lock_fork = false;
        cfg.allow_auto_fork = false;
        cfg.auto_takeover_desktop_sessions = false;
        if cfg.wake_stabilize_min_secs < 30 {
            cfg.wake_stabilize_min_secs = 30;
        }
        if cfg.wake_stabilize_max_secs < cfg.wake_stabilize_min_secs {
            cfg.wake_stabilize_max_secs = 60;
        }
        cfg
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

/// 安全清空当前日志文件并删除所有已轮转的历史日志文件（保留全部配置、任务状态与数据目录）。
/// 返回清理的文件数量；清理后自动重新初始化日志并写入一条新的清除操作审计日志。
pub fn clear_all_logs() -> AppResult<usize> {
    let dir = log_dir();
    let current = log_file_path();
    let logger = LOGGER.get_or_init(|| {
        Mutex::new(RotatingLogger {
            path: current.clone(),
            max_bytes: 2 * 1024 * 1024,
            keep_files: 3,
        })
    });
    let mut guard = logger
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // 确保 logger 指向当前活跃日志目录（兼容测试中动态切换 AGENT_AWAKE_DATA_DIR）
    guard.path = current.clone();
    let cleared = clear_logs_locked(&dir, &current)?;
    guard.write_entry(
        "INFO",
        "log",
        &format!(
            "用户已手动清除历史日志（共清理 {cleared} 个日志文件；任务状态、用户配置、会话标识、自动续跑计划与睡眠策略均已完整保留）"
        ),
    );
    Ok(cleared)
}

/// 在指定日志目录执行安全清空（供隔离单元测试直接验证）。
pub fn clear_logs_in_dir(dir: &Path, main_log_path: &Path) -> AppResult<usize> {
    let cleared = clear_logs_locked(dir, main_log_path)?;
    let logger = RotatingLogger {
        path: main_log_path.to_path_buf(),
        max_bytes: 2 * 1024 * 1024,
        keep_files: 3,
    };
    logger.write_entry(
        "INFO",
        "log",
        &format!(
            "用户已手动清除历史日志（共清理 {cleared} 个日志文件；任务状态、用户配置、会话标识、自动续跑计划与睡眠策略均已完整保留）"
        ),
    );
    Ok(cleared)
}

fn clear_logs_locked(dir: &Path, main_log_path: &Path) -> AppResult<usize> {
    let mut cleared = 0usize;
    fs::create_dir_all(dir)?;

    let main_name = main_log_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("agent-awake.log");

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            // 仅清理日志目录内的日志文件与轮转文件，绝不删除 config.json / pending_resumes.json 或父目录
            let is_main = name.eq_ignore_ascii_case(main_name);
            let is_rotated = name.starts_with(&format!("{main_name}."));
            let is_aux_log = name.ends_with(".log")
                || name.contains(".log.")
                || name.starts_with("resume-")
                || name.starts_with("cli-unattended-")
                || name.starts_with("uia-");

            if is_main {
                // 若文件被其他查看器（如 Notepad）以共享方式打开，截断清空比直接删除更安全
                match OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&path)
                {
                    Ok(mut f) => {
                        let _ = f.flush();
                        cleared += 1;
                    }
                    Err(_) => {
                        // 回退：重命名旧文件并重建空文件
                        let stale =
                            dir.join(format!("{main_name}.stale-{}", crate::models::new_id()));
                        if fs::rename(&path, &stale).is_ok() {
                            let _ = fs::remove_file(&stale);
                            let _ = OpenOptions::new()
                                .create(true)
                                .write(true)
                                .truncate(true)
                                .open(&path);
                            cleared += 1;
                        }
                    }
                }
            } else if is_rotated || is_aux_log {
                let removed = fs::remove_file(&path).is_ok();
                let truncated = !removed
                    && OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&path)
                        .is_ok();
                if removed || truncated {
                    cleared += 1;
                }
            }
        }
    }

    // 确保主日志文件存在以便重新初始化写入
    if !main_log_path.exists() {
        let _ = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(main_log_path);
    }

    Ok(cleared)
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
            let clean = crate::system::redact_secrets(&message.replace(['\r', '\n'], " "));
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
