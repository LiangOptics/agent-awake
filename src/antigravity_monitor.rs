//! Antigravity 官方本地状态监控器（只读 `conversation_summaries.db` + 存活校验后的 `language_server`）。
//!
//! 检测信号融合原则：
//! 1. 主通道：官方 Antigravity 2.0 生命周期 Hooks (`~/.gemini/config/hooks.json`)。
//! 2. 权威校核通道（本模块）：只读监测 `~/.gemini/antigravity/conversation_summaries.db` 与
//!    `~/.gemini/antigravity-cli/conversation_summaries.db` 中 `status = 'CASCADE_RUN_STATUS_RUNNING'`
//!    或 `not_fully_idle = 1` 且 `killed = 0` 的会话。
//! 3. 进程存活校验：仅当 `language_server.exe` 或 `agy.exe` 真实存活时才采信活跃行，防止崩溃残留导致永久防睡眠。
//! 4. 空闲隔离：当所有会话均为 `CASCADE_RUN_STATUS_IDLE` 且 `not_fully_idle = 0` 时返回空集，
//!    即使 Antigravity 窗口、Language Server 与代码索引常驻内存也绝不误触发防睡眠！

use crate::models::{strip_verbatim_prefix, TaskState};
use crate::system;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// 单条 Antigravity 活跃会话摘要。
#[derive(Clone, Debug)]
pub struct AntigravityActiveConversation {
    pub conversation_id: String,
    pub title: String,
    pub cwd: Option<String>,
    pub state: TaskState,
    pub language_server_pid: Option<i32>,
}

/// Antigravity 一次轮询的结果（区分“查询成功但全部空闲”与“查询不可用”）。
#[derive(Clone, Debug, Default)]
pub struct AntigravityPollResult {
    pub active: Vec<AntigravityActiveConversation>,
    /// 至少成功读取了一个官方状态库（或确认无运行中的 Antigravity 进程），结果具有权威性。
    pub authoritative: bool,
}

pub struct AntigravityMonitor {
    gemini_dir: PathBuf,
    last_db_mtimes: Vec<(PathBuf, Option<SystemTime>, u64)>,
    cached_active: Vec<AntigravityActiveConversation>,
}

impl AntigravityMonitor {
    pub fn new(gemini_dir: PathBuf) -> Self {
        Self {
            gemini_dir,
            last_db_mtimes: Vec::new(),
            cached_active: Vec::new(),
        }
    }

    pub fn default_gemini_dir() -> PathBuf {
        dirs::home_dir().unwrap_or_default().join(".gemini")
    }

    /// 轮询 Antigravity 活跃会话（同时监测 .db 与 .db-wal 变化，空闲无变化时零 SQLite 开销）。
    pub fn poll(&mut self) -> AntigravityPollResult {
        let ls_pid = find_live_language_server_pid(&self.gemini_dir);
        let agy_pid = find_live_agy_cli_pid();
        if ls_pid.is_none() && agy_pid.is_none() {
            // 既没有 language_server 也没有 agy CLI 运行，绝不因残留 DB 记录误保活
            self.cached_active.clear();
            return AntigravityPollResult {
                active: Vec::new(),
                authoritative: true,
            };
        }

        let db_paths = [
            (
                self.gemini_dir
                    .join("antigravity")
                    .join("conversation_summaries.db"),
                ls_pid,
            ),
            (
                self.gemini_dir
                    .join("antigravity-cli")
                    .join("conversation_summaries.db"),
                agy_pid.or(ls_pid),
            ),
        ];

        // SQLite WAL 模式下写入会先落盘到 `-wal`，必须同时检查主库与 `-wal` 文件指纹！
        let mut current_sig: Vec<(PathBuf, Option<SystemTime>, u64)> = Vec::new();
        for (p, _) in &db_paths {
            for candidate in [p.clone(), wal_sibling(p)] {
                let meta = fs::metadata(&candidate).ok();
                current_sig.push((
                    candidate,
                    meta.as_ref().and_then(|m| m.modified().ok()),
                    meta.map(|m| m.len()).unwrap_or(0),
                ));
            }
        }

        // 若主库与 WAL 文件均未变化且当前无活跃项，直接返回空，避免无意义 SQLite 打开
        if current_sig == self.last_db_mtimes && self.cached_active.is_empty() {
            return AntigravityPollResult {
                active: Vec::new(),
                authoritative: true,
            };
        }
        self.last_db_mtimes = current_sig;

        let mut active = Vec::new();
        let mut any_queried = false;
        for (db_path, pid_opt) in &db_paths {
            if pid_opt.is_none() || !db_path.is_file() {
                continue;
            }
            if let Ok(rows) = query_running_rows(db_path) {
                any_queried = true;
                for (cid, title, uri, status, not_fully_idle) in rows {
                    let cwd = parse_workspace_uri(uri.as_deref());
                    let state = if status == "CASCADE_RUN_STATUS_RUNNING" {
                        if pid_opt.is_some_and(system::has_ssh_descendant) {
                            TaskState::RunningRemoteSsh
                        } else {
                            TaskState::RunningReasoning
                        }
                    } else if not_fully_idle {
                        TaskState::BackgroundSubtask
                    } else {
                        continue;
                    };
                    let display_title = if title.trim().is_empty() {
                        format!("Antigravity · {}", &cid[..cid.len().min(8)])
                    } else {
                        format!(
                            "Antigravity · {}",
                            title.chars().take(60).collect::<String>()
                        )
                    };
                    active.push(AntigravityActiveConversation {
                        conversation_id: cid,
                        title: display_title,
                        cwd,
                        state,
                        language_server_pid: *pid_opt,
                    });
                }
            }
        }

        self.cached_active = active.clone();
        AntigravityPollResult {
            active,
            authoritative: any_queried,
        }
    }
}

fn wal_sibling(db_path: &Path) -> PathBuf {
    let mut s = db_path.as_os_str().to_owned();
    s.push("-wal");
    PathBuf::from(s)
}

/// 查询指定 Antigravity 会话是否已处于运行态（用于自动续跑前防重入检查）。
pub fn is_conversation_currently_running(gemini_dir: &Path, conversation_id: &str) -> bool {
    if !conversation_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return false;
    }
    for sub in ["antigravity", "antigravity-cli"] {
        let db = gemini_dir.join(sub).join("conversation_summaries.db");
        if !db.is_file() {
            continue;
        }
        #[cfg(windows)]
        {
            let sql = format!(
                "SELECT status, not_fully_idle FROM conversation_summaries \
                 WHERE conversation_id = '{conversation_id}' AND COALESCE(killed, 0) = 0 LIMIT 1;"
            );
            if let Ok(rows) = system::winsqlite::query_rows(&db, &sql) {
                if let Some(row) = rows.first() {
                    let st = row.first().and_then(|v| v.as_deref()).unwrap_or("");
                    let nfi = row.get(1).and_then(|v| v.as_deref()).unwrap_or("0");
                    if st == "CASCADE_RUN_STATUS_RUNNING" || nfi == "1" {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// 自动发现本机 `agy.exe` 路径。
pub fn discover_agy_binary(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = configured.filter(|s| !s.trim().is_empty()) {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Some(local) = dirs::data_local_dir() {
        let candidate = local.join("agy").join("bin").join("agy.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

type RunningSessionRow = (String, String, Option<String>, String, bool);

fn query_running_rows(db_path: &Path) -> Result<Vec<RunningSessionRow>, String> {
    #[cfg(windows)]
    {
        let sql = "SELECT conversation_id, COALESCE(title, ''), workspace_uris, COALESCE(status, ''), COALESCE(not_fully_idle, 0) \
                   FROM conversation_summaries \
                   WHERE COALESCE(killed, 0) = 0 AND (status = 'CASCADE_RUN_STATUS_RUNNING' OR COALESCE(not_fully_idle, 0) = 1);";
        let rows = system::winsqlite::query_rows(db_path, sql)?;
        let mut out = Vec::new();
        for row in rows {
            let cid = row.first().and_then(|v| v.clone()).unwrap_or_default();
            if cid.is_empty() {
                continue;
            }
            let title = row.get(1).and_then(|v| v.clone()).unwrap_or_default();
            let uri = row.get(2).and_then(|v| v.clone());
            let status = row.get(3).and_then(|v| v.clone()).unwrap_or_default();
            let nfi = row.get(4).and_then(|v| v.as_deref()) == Some("1");
            out.push((cid, title, uri, status, nfi));
        }
        Ok(out)
    }
    #[cfg(not(windows))]
    {
        let _ = db_path;
        Ok(Vec::new())
    }
}

/// 扫描 `~/.gemini/antigravity/daemon/hub_*.json` 并核实 `pid` 确实为当前存活的 `language_server` 进程。
fn find_live_language_server_pid(gemini_dir: &Path) -> Option<i32> {
    let daemon_dir = gemini_dir.join("antigravity").join("daemon");
    if let Ok(entries) = fs::read_dir(&daemon_dir) {
        let mut files: Vec<(SystemTime, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "json") {
                    let m = e.metadata().ok()?.modified().ok()?;
                    Some((m, p))
                } else {
                    None
                }
            })
            .collect();
        files.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, path) in files.into_iter().take(5) {
            if let Ok(bytes) = fs::read(&path) {
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    if let Some(pid) = v.get("pid").and_then(Value::as_i64).map(|p| p as i32) {
                        if let Some((_, name)) = system::parent_and_name(pid) {
                            if name == "language_server" && system::process_identity(pid).is_some()
                            {
                                return Some(pid);
                            }
                        }
                    }
                }
            }
        }
    }
    // 回退检查进程表中是否存在 language_server.exe
    system::list_processes()
        .into_iter()
        .find(|(_, _, name)| name == "language_server")
        .map(|(pid, _, _)| pid)
}

fn find_live_agy_cli_pid() -> Option<i32> {
    system::list_processes()
        .into_iter()
        .find(|(_, _, name)| name == "agy")
        .map(|(pid, _, _)| pid)
}

fn parse_workspace_uri(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let first = s.split([',', '\n', ' ']).find(|p| !p.trim().is_empty())?;
    let trimmed = first.trim().trim_matches(['"', '[', ']']);
    let path = trimmed
        .strip_prefix("file:///")
        .or_else(|| trimmed.strip_prefix("file://"))
        .unwrap_or(trimmed)
        .replace("%20", " ")
        .replace("%3A", ":")
        .replace("%3a", ":")
        .replace('/', "\\");
    Some(strip_verbatim_prefix(&path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_workspace_uri() {
        assert_eq!(
            parse_workspace_uri(Some("file:///e%3A/Antigravity/PC")),
            Some("e:\\Antigravity\\PC".to_string())
        );
    }
}
