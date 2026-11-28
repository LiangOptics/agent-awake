//! Codex 增量结构化日志监控（`~/.codex/sessions/**/*.jsonl`）、SQLite 会话元数据读取与按需只读额度查询。
//! - 只读 ChatGPT 额度查询逻辑改编自 Barista (`rust/barista/src/codex_account.rs`, Copyright (c) 2026 Connor Bescos, MIT License)。
//! - 仅读取自动续跑与防睡眠所需的最小字段，绝不保存 Token/Cookie，绝不构建额度统计仪表盘。

use crate::models::*;
use crate::registry::is_quota_error_message;
use crate::system;
use chrono::{NaiveDateTime, TimeZone};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Codex 会话元数据（来自 `~/.codex/state_5.sqlite` 只读查询）。
#[derive(Clone, Debug, Default)]
pub struct CodexThreadMeta {
    pub session_id: String,
    pub cwd: String,
    pub sandbox_policy: Option<String>,
    pub approval_mode: Option<String>,
    pub model: Option<String>,
    pub thread_source: Option<String>,
    pub updated_at: i64,
}

/// 单个 Rollout JSONL 文件的增量读取游标。
#[derive(Default)]
struct RolloutCursor {
    offset: u64,
    session_id: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    is_internal_guardian: bool,
    last_primary_resets_at: Option<f64>,
    last_primary_used_pct: Option<f64>,
    last_secondary_resets_at: Option<f64>,
    last_secondary_used_pct: Option<f64>,
    last_active_turn_id: Option<String>,
    initialized: bool,
}

/// 增量跟踪近期 Codex rollout 日志，识别 `task_started` / `task_complete` / `turn_aborted` / `usage_limit_exceeded`。
pub struct CodexRolloutMonitor {
    codex_home: PathBuf,
    cursors: HashMap<PathBuf, RolloutCursor>,
    boot_time: f64,
}

impl CodexRolloutMonitor {
    pub fn new(codex_home: PathBuf) -> Self {
        Self {
            codex_home,
            cursors: HashMap::new(),
            boot_time: now(),
        }
    }

    pub fn default_home() -> PathBuf {
        std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".codex"))
    }

    /// 扫描最近 24 小时内修改过的 rollout JSONL 并仅增量读取新增行（极低 CPU 与磁盘开销）。
    pub fn poll(&mut self) -> Vec<AgentEventPayload> {
        let sessions_dir = self.codex_home.join("sessions");
        if !sessions_dir.is_dir() {
            return Vec::new();
        }
        let cutoff = now() - 86_400.0;
        let mut recent_files = Vec::new();
        collect_recent_jsonl(&sessions_dir, cutoff, &mut recent_files);

        let mut events = Vec::new();
        for path in recent_files {
            self.poll_file(&path, &mut events);
        }
        events
    }

    fn poll_file(&mut self, path: &Path, out: &mut Vec<AgentEventPayload>) {
        let Ok(meta) = fs::metadata(path) else {
            return;
        };
        let file_len = meta.len();
        let cursor = self.cursors.entry(path.to_path_buf()).or_default();

        // 首次启动时先快速扫描文件头与当前位置以建立元数据，不重放历史已结束事件；
        // 但若文件末尾最后一条任务事件是刚刚开始的 `task_started` 且尚未 `task_complete`，则会上报当前仍在运行的任务！
        if !cursor.initialized {
            cursor.initialized = true;
            if let Ok(mut file) = File::open(path) {
                let mut reader = BufReader::new(&mut file);
                let mut line = String::new();
                let mut last_open_turn_time: Option<f64> = None;
                let mut last_event_ts: f64 = 0.0;
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    if let Ok(val) = serde_json::from_str::<Value>(&line) {
                        let ts = val
                            .get("timestamp")
                            .and_then(Value::as_str)
                            .and_then(parse_rfc3339)
                            .unwrap_or(0.0);
                        if ts > last_event_ts {
                            last_event_ts = ts;
                        }
                        update_cursor_meta(cursor, &val);
                        if let Some(p) = val.get("payload").and_then(Value::as_object) {
                            match p.get("type").and_then(Value::as_str) {
                                Some("task_started") => last_open_turn_time = Some(ts),
                                Some("task_complete") | Some("turn_aborted") => {
                                    last_open_turn_time = None;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                cursor.offset = file_len;
                // 若程序启动时发现 Codex 有一个正在进行中（最近 15 分钟内仍有写入且未闭合）的用户会话，立即纳入保护
                if !cursor.is_internal_guardian {
                    if let (Some(sid), Some(open_ts)) = (&cursor.session_id, last_open_turn_time) {
                        if self.boot_time - last_event_ts < 900.0 && open_ts > 0.0 {
                            out.push(AgentEventPayload {
                                agent: AgentKind::Codex,
                                session_id: sid.clone(),
                                event_name: "task_started".to_string(),
                                state: Some(TaskState::RunningReasoning),
                                source: DetectionSource::StructuredLog,
                                title: None,
                                cwd: cursor.cwd.clone(),
                                detail: Some("检测到正在进行的 Codex 会话".to_string()),
                                process_id: None,
                                background_pids: Vec::new(),
                                event_time: Some(now()),
                                quota_reset_at: None,
                                reset_time_source: None,
                                error_message: None,
                                fully_idle: None,
                                model: cursor.model.clone(),
                                client_kind: Some(ResumeClientKind::Codex),
                            });
                        }
                    }
                }
            }
            return;
        }

        if file_len < cursor.offset {
            cursor.offset = 0;
        }
        if file_len == cursor.offset {
            return;
        }

        let Ok(mut file) = File::open(path) else {
            return;
        };
        if file.seek(SeekFrom::Start(cursor.offset)).is_err() {
            return;
        }

        let mut reader = BufReader::new(file);
        let mut line = String::new();
        loop {
            line.clear();
            let read_n = match reader.read_line(&mut line) {
                Ok(n) => n,
                Err(_) => break,
            };
            if read_n == 0 {
                break;
            }
            if !line.ends_with('\n') {
                // 半行尚未刷盘，保留 offset 下次重读
                break;
            }
            cursor.offset += read_n as u64;
            if let Ok(val) = serde_json::from_str::<Value>(&line) {
                if let Some(ev) = process_rollout_value(cursor, &val) {
                    out.push(ev);
                }
            }
        }
    }
}

fn collect_recent_jsonl(dir: &Path, cutoff_epoch: f64, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            collect_recent_jsonl(&path, cutoff_epoch, out);
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            if let Ok(meta) = entry.metadata() {
                if let Ok(modified) = meta.modified() {
                    let m_secs = modified
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(0.0);
                    if m_secs >= cutoff_epoch {
                        out.push(path);
                    }
                }
            }
        }
    }
}

fn update_cursor_meta(cursor: &mut RolloutCursor, val: &Value) {
    let payload = val.get("payload").unwrap_or(&Value::Null);
    match val.get("type").and_then(Value::as_str) {
        Some("session_meta") => {
            if let Some(id) = payload
                .get("id")
                .or_else(|| payload.get("session_id"))
                .and_then(Value::as_str)
            {
                cursor.session_id = Some(id.to_string());
            }
            if let Some(cwd) = payload.get("cwd").and_then(Value::as_str) {
                if !cwd.is_empty() {
                    cursor.cwd = Some(strip_verbatim_prefix(cwd));
                }
            }
            if payload.get("source").and_then(Value::as_str) == Some("guardian_review")
                || payload.get("thread_source").and_then(Value::as_str) == Some("guardian_review")
            {
                cursor.is_internal_guardian = true;
            }
        }
        Some("turn_context") => {
            if let Some(m) = payload.get("model").and_then(Value::as_str) {
                if m == "codex-auto-review" {
                    cursor.is_internal_guardian = true;
                }
                cursor.model = Some(m.to_string());
            }
            if cursor.cwd.is_none() {
                if let Some(cwd) = payload.get("cwd").and_then(Value::as_str) {
                    if !cwd.is_empty() {
                        cursor.cwd = Some(strip_verbatim_prefix(cwd));
                    }
                }
            }
        }
        Some("event_msg") if payload.get("type").and_then(Value::as_str) == Some("token_count") => {
            if let Some(rl) = payload.get("rate_limits").and_then(Value::as_object) {
                if let Some(p) = rl.get("primary").and_then(Value::as_object) {
                    if let Some(r) = p.get("resets_at").and_then(Value::as_f64) {
                        cursor.last_primary_resets_at = Some(r);
                    }
                    if let Some(u) = p.get("used_percent").and_then(Value::as_f64) {
                        cursor.last_primary_used_pct = Some(u);
                    }
                }
                if let Some(s) = rl.get("secondary").and_then(Value::as_object) {
                    if let Some(r) = s.get("resets_at").and_then(Value::as_f64) {
                        cursor.last_secondary_resets_at = Some(r);
                    }
                    if let Some(u) = s.get("used_percent").and_then(Value::as_f64) {
                        cursor.last_secondary_used_pct = Some(u);
                    }
                }
            }
        }
        _ => {}
    }
}

fn process_rollout_value(cursor: &mut RolloutCursor, val: &Value) -> Option<AgentEventPayload> {
    update_cursor_meta(cursor, val);
    if cursor.is_internal_guardian {
        return None;
    }
    let session_id = cursor.session_id.clone()?;
    let ts = val
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339)
        .unwrap_or_else(now);
    let top_type = val.get("type").and_then(Value::as_str)?;
    let payload = val.get("payload").and_then(Value::as_object)?;

    if top_type == "response_item" {
        // 工具调用事件（含 SSH 命令识别）
        let pt = payload.get("type").and_then(Value::as_str).unwrap_or("");
        if matches!(pt, "custom_tool_call" | "function_call") {
            let input_str = payload
                .get("input")
                .or_else(|| payload.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let is_ssh = system::is_ssh_command_text(input_str);
            return Some(AgentEventPayload {
                agent: AgentKind::Codex,
                session_id,
                event_name: "PreToolUse".to_string(),
                state: Some(if is_ssh {
                    TaskState::RunningRemoteSsh
                } else {
                    TaskState::RunningTool
                }),
                source: DetectionSource::StructuredLog,
                title: None,
                cwd: cursor.cwd.clone(),
                detail: Some(if is_ssh {
                    "SSH 远程命令".to_string()
                } else {
                    payload
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string()
                }),
                process_id: None,
                background_pids: Vec::new(),
                event_time: Some(ts),
                quota_reset_at: None,
                reset_time_source: None,
                error_message: None,
                fully_idle: None,
                model: cursor.model.clone(),
                client_kind: Some(ResumeClientKind::Codex),
            });
        }
        return None;
    }

    if top_type != "event_msg" {
        return None;
    }

    let event_type = payload.get("type").and_then(Value::as_str)?;
    match event_type {
        "task_started" => {
            cursor.last_active_turn_id = payload
                .get("turn_id")
                .and_then(Value::as_str)
                .map(String::from);
            Some(AgentEventPayload {
                agent: AgentKind::Codex,
                session_id,
                event_name: "task_started".to_string(),
                state: Some(TaskState::RunningReasoning),
                source: DetectionSource::StructuredLog,
                title: None,
                cwd: cursor.cwd.clone(),
                detail: Some("Codex 回合开始".to_string()),
                process_id: None,
                background_pids: Vec::new(),
                event_time: Some(ts),
                quota_reset_at: None,
                reset_time_source: None,
                error_message: None,
                fully_idle: None,
                model: cursor.model.clone(),
                client_kind: Some(ResumeClientKind::Codex),
            })
        }
        "turn_aborted" => {
            cursor.last_active_turn_id = None;
            Some(AgentEventPayload {
                agent: AgentKind::Codex,
                session_id,
                event_name: "turn_aborted".to_string(),
                state: Some(TaskState::Canceled),
                source: DetectionSource::StructuredLog,
                title: None,
                cwd: cursor.cwd.clone(),
                detail: payload
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(String::from),
                process_id: None,
                background_pids: Vec::new(),
                event_time: Some(ts),
                quota_reset_at: None,
                reset_time_source: None,
                error_message: None,
                fully_idle: None,
                model: cursor.model.clone(),
                client_kind: Some(ResumeClientKind::Codex),
            })
        }
        "task_complete" => {
            cursor.last_active_turn_id = None;
            let err_obj = payload.get("error").and_then(Value::as_object);
            let codex_err_info = err_obj
                .and_then(|e| e.get("codex_error_info"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let err_msg = err_obj
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .map(String::from);
            let is_quota = codex_err_info == "usage_limit_exceeded"
                || err_msg.as_deref().is_some_and(is_quota_error_message);

            let (quota_reset_at, reset_source) = if is_quota {
                resolve_codex_reset_time(cursor, err_msg.as_deref(), ts)
            } else {
                (None, None)
            };

            Some(AgentEventPayload {
                agent: AgentKind::Codex,
                session_id,
                event_name: "task_complete".to_string(),
                state: Some(if is_quota {
                    TaskState::QuotaExhausted
                } else {
                    TaskState::Completed
                }),
                source: DetectionSource::StructuredLog,
                title: None,
                cwd: cursor.cwd.clone(),
                detail: err_msg.clone(),
                process_id: None,
                background_pids: Vec::new(),
                event_time: Some(ts),
                quota_reset_at,
                reset_time_source: reset_source,
                error_message: err_msg,
                fully_idle: None,
                model: cursor.model.clone(),
                client_kind: Some(ResumeClientKind::Codex),
            })
        }
        "token_count" if cursor.last_active_turn_id.is_some() => Some(AgentEventPayload {
            agent: AgentKind::Codex,
            session_id,
            event_name: "heartbeat".to_string(),
            state: Some(TaskState::RunningReasoning),
            source: DetectionSource::StructuredLog,
            title: None,
            cwd: cursor.cwd.clone(),
            detail: Some("模型响应中".to_string()),
            process_id: None,
            background_pids: Vec::new(),
            event_time: Some(ts),
            quota_reset_at: None,
            reset_time_source: None,
            error_message: None,
            fully_idle: None,
            model: cursor.model.clone(),
            client_kind: Some(ResumeClientKind::Codex),
        }),
        _ => None,
    }
}

fn resolve_codex_reset_time(
    cursor: &RolloutCursor,
    err_msg: Option<&str>,
    now_ts: f64,
) -> (Option<f64>, Option<ResetTimeSource>) {
    // 1. 优先从错误信息中精确解析 "try again at Nov 28th, 2026 2:05 AM."（该文案直接标明本次触发限制的窗口）
    if let Some(msg) = err_msg {
        if let Some(parsed) = parse_codex_try_again_time(msg) {
            if parsed > now_ts - 60.0 {
                return (Some(parsed), Some(ResetTimeSource::ErrorMessageParsed));
            }
        }
    }
    // 2. 次选 token_count 中的 rate_limits.primary / secondary 重置时间戳
    if cursor.last_secondary_used_pct.is_some_and(|p| p >= 99.0) {
        if let Some(sec) = cursor.last_secondary_resets_at.filter(|&t| t > now_ts) {
            return (Some(sec), Some(ResetTimeSource::RateLimitTimestamp));
        }
    }
    if let Some(pri) = cursor.last_primary_resets_at.filter(|&t| t > now_ts) {
        return (Some(pri), Some(ResetTimeSource::RateLimitTimestamp));
    }
    if let Some(sec) = cursor.last_secondary_resets_at.filter(|&t| t > now_ts) {
        return (Some(sec), Some(ResetTimeSource::RateLimitTimestamp));
    }
    (None, Some(ResetTimeSource::ConfiguredFallback))
}

/// 解析 Codex 额度错误文案中的恢复时间，例如：
/// `... try again at Nov 28th, 2026 2:05 AM.`
pub fn parse_codex_try_again_time(message: &str) -> Option<f64> {
    let idx = message.to_ascii_lowercase().find("try again at ")?;
    let tail = message[idx + "try again at ".len()..]
        .trim()
        .trim_end_matches('.');
    // 去掉英文序数词后缀 (1st / 2nd / 3rd / 28th)
    let cleaned = strip_ordinal_suffix(tail);
    let naive = NaiveDateTime::parse_from_str(&cleaned, "%b %d, %Y %I:%M %p")
        .or_else(|_| NaiveDateTime::parse_from_str(&cleaned, "%B %d, %Y %I:%M %p"))
        .ok()?;
    let local_dt = chrono::Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| chrono::Local.from_local_datetime(&naive).latest())?;
    Some(local_dt.timestamp() as f64)
}

fn strip_ordinal_suffix(input: &str) -> String {
    let tokens: Vec<String> = input
        .split_whitespace()
        .map(|tok| {
            let (core, punct) = if let Some(c) = tok.strip_suffix(',') {
                (c, ",")
            } else {
                (tok, "")
            };
            let trimmed = core
                .strip_suffix("st")
                .or_else(|| core.strip_suffix("nd"))
                .or_else(|| core.strip_suffix("rd"))
                .or_else(|| core.strip_suffix("th"));
            if let Some(num) = trimmed {
                if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                    return format!("{num}{punct}");
                }
            }
            tok.to_string()
        })
        .collect();
    tokens.join(" ")
}

/// 从 `~/.codex/state_5.sqlite` 以只读方式读取指定会话的权威工作目录、沙箱与审批策略。
pub fn read_thread_meta(codex_home: &Path, session_id: &str) -> Option<CodexThreadMeta> {
    #[cfg(windows)]
    {
        if !session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return None;
        }
        let db = codex_home.join("state_5.sqlite");
        let sql = format!(
            "SELECT id, cwd, sandbox_policy, approval_mode, model, thread_source, updated_at \
             FROM threads WHERE id = '{session_id}' LIMIT 1;"
        );
        let rows = system::winsqlite::query_rows(&db, &sql).ok()?;
        let row = rows.into_iter().next()?;
        Some(CodexThreadMeta {
            session_id: row.first().and_then(|v| v.clone()).unwrap_or_default(),
            cwd: strip_verbatim_prefix(row.get(1).and_then(|v| v.as_deref()).unwrap_or("")),
            sandbox_policy: row.get(2).and_then(|v| v.clone()),
            approval_mode: row.get(3).and_then(|v| v.clone()),
            model: row.get(4).and_then(|v| v.clone()),
            thread_source: row.get(5).and_then(|v| v.clone()),
            updated_at: row
                .get(6)
                .and_then(|v| v.as_deref())
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0),
        })
    }
    #[cfg(not(windows))]
    {
        let _ = (codex_home, session_id);
        None
    }
}

/// 按需只读查询 ChatGPT 账户额度重置状态（仅用于确认额度是否恢复，绝不记录/修改/刷新 auth.json）。
/// 改编自 Barista `rust/barista/src/codex_account.rs`。
#[derive(Clone, Debug)]
pub struct CodexQuotaProbe {
    pub primary_used_percent: Option<f64>,
    pub primary_resets_at: Option<f64>,
    pub secondary_used_percent: Option<f64>,
    pub secondary_resets_at: Option<f64>,
}

impl CodexQuotaProbe {
    pub fn is_available(&self) -> bool {
        let primary_ok = self.primary_used_percent.is_none_or(|p| p < 99.5);
        let secondary_ok = self.secondary_used_percent.is_none_or(|p| p < 99.5);
        primary_ok && secondary_ok
    }

    pub fn next_reset_at(&self, now_ts: f64) -> Option<f64> {
        if self.secondary_used_percent.is_some_and(|p| p >= 99.5) {
            if let Some(t) = self.secondary_resets_at.filter(|&t| t > now_ts) {
                return Some(t);
            }
        }
        if self.primary_used_percent.is_some_and(|p| p >= 99.5) {
            if let Some(t) = self.primary_resets_at.filter(|&t| t > now_ts) {
                return Some(t);
            }
        }
        None
    }
}

pub fn query_codex_quota_readonly(codex_home: &Path) -> Result<CodexQuotaProbe, String> {
    let auth_path = codex_home.join("auth.json");
    let raw = fs::read(&auth_path).map_err(|_| "未找到 Codex 登录凭据".to_string())?;
    let auth: Value =
        serde_json::from_slice(&raw).map_err(|_| "无法解析 Codex 登录文件".to_string())?;
    let tokens = auth.get("tokens").ok_or("未使用 ChatGPT 账户登录")?;
    let token = tokens
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty() && !t.contains(['\r', '\n']))
        .ok_or("未找到有效访问令牌")?;
    let account = tokens
        .get("account_id")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty() && !a.contains(['\r', '\n']));

    // 通过 curl -K - 从 stdin 传入 Header，避免令牌出现在命令行参数中！
    let mut header_cfg = format!("header = \"Authorization: Bearer {token}\"\n");
    if let Some(acc) = account {
        header_cfg.push_str(&format!("header = \"ChatGPT-Account-Id: {acc}\"\n"));
    }
    header_cfg.push_str(&format!(
        "header = \"User-Agent: AgentAwake/{VERSION}\"\nheader = \"Accept: application/json\"\n"
    ));

    let mut child = system::no_window_command("curl.exe")
        .args([
            "-sS",
            "--proto",
            "=https",
            "--max-time",
            "15",
            "-K",
            "-",
            "https://chatgpt.com/backend-api/wham/usage",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("无法启动 curl.exe: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(header_cfg.as_bytes());
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("查询 ChatGPT 额度接口失败".to_string());
    }
    let body: Value =
        serde_json::from_slice(&output.stdout).map_err(|_| "额度响应非 JSON".to_string())?;
    let rl = body.get("rate_limit").ok_or("响应缺少 rate_limit 字段")?;
    Ok(CodexQuotaProbe {
        primary_used_percent: rl
            .get("primary_window")
            .and_then(|w| w.get("used_percent"))
            .and_then(Value::as_f64),
        primary_resets_at: rl
            .get("primary_window")
            .and_then(|w| w.get("reset_at"))
            .and_then(Value::as_f64),
        secondary_used_percent: rl
            .get("secondary_window")
            .and_then(|w| w.get("used_percent"))
            .and_then(Value::as_f64),
        secondary_resets_at: rl
            .get("secondary_window")
            .and_then(|w| w.get("reset_at"))
            .and_then(Value::as_f64),
    })
}

/// 自动探测本机可用的 `codex.exe` 路径（优先用户配置，其次 Codex Desktop 内置新版，再次 npm 全局）。
pub fn discover_codex_binary(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = configured.filter(|s| !s.trim().is_empty()) {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Some(local) = dirs::data_local_dir() {
        let bin_root = local.join("OpenAI").join("Codex").join("bin");
        if let Ok(entries) = fs::read_dir(&bin_root) {
            let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = entries
                .flatten()
                .map(|e| e.path().join("codex.exe"))
                .filter(|p| p.is_file())
                .filter_map(|p| {
                    let m = fs::metadata(&p).ok()?.modified().ok()?;
                    Some((m, p))
                })
                .collect();
            candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
            if let Some((_, newest)) = candidates.into_iter().next() {
                return Some(newest);
            }
        }
    }
    if let Some(roaming) = dirs::config_dir() {
        let npm_cmd = roaming.join("npm").join("codex.cmd");
        if npm_cmd.is_file() {
            return Some(npm_cmd);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_codex_try_again_timestamp() {
        let msg = "You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at Nov 28th, 2026 2:05 AM.";
        let ts = parse_codex_try_again_time(msg).expect("should parse Nov 28th, 2026 2:05 AM");
        assert!(ts > 1_700_000_000.0);
    }

    #[test]
    fn rollout_parser_extracts_task_started_quota_and_abort() {
        let mut cursor = RolloutCursor::default();
        let meta: Value = serde_json::from_str(
            r#"{"timestamp":"2026-11-28T05:00:00Z","type":"session_meta","payload":{"id":"sess-1","cwd":"E:\\Proj"}}"#,
        )
        .unwrap();
        assert!(process_rollout_value(&mut cursor, &meta).is_none());

        let started: Value = serde_json::from_str(
            r#"{"timestamp":"2026-11-28T05:00:01Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
        )
        .unwrap();
        let ev1 = process_rollout_value(&mut cursor, &started).unwrap();
        assert_eq!(ev1.state, Some(TaskState::RunningReasoning));

        let quota: Value = serde_json::from_str(
            r#"{"timestamp":"2026-11-27T15:28:18Z","type":"event_msg","payload":{"type":"task_complete","error":{"message":"You’ve hit your usage limit. try again at Nov 28th, 2026 2:05 AM.","codex_error_info":"usage_limit_exceeded"}}}"#,
        )
        .unwrap();
        let ev2 = process_rollout_value(&mut cursor, &quota).unwrap();
        assert_eq!(ev2.state, Some(TaskState::QuotaExhausted));
        assert!(ev2.quota_reset_at.is_some());

        let abort: Value = serde_json::from_str(
            r#"{"timestamp":"2026-11-28T05:06:00Z","type":"event_msg","payload":{"type":"turn_aborted","reason":"interrupted"}}"#,
        )
        .unwrap();
        let ev3 = process_rollout_value(&mut cursor, &abort).unwrap();
        assert_eq!(ev3.state, Some(TaskState::Canceled));
    }
}
