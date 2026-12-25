//! Codex 增量结构化日志监控（`~/.codex/sessions/**/*.jsonl`）、SQLite 会话元数据读取与按需只读额度查询。
//! - 只读 ChatGPT 额度查询逻辑改编自 Barista (`rust/barista/src/codex_account.rs`, Copyright (c) 2026 Connor Bescos, MIT License)。
//! - 仅读取自动续跑与防睡眠所需的最小字段，绝不保存 Token/Cookie，绝不构建额度统计仪表盘。

use crate::models::*;
use crate::registry::is_quota_error_message;
use crate::system;
use chrono::{NaiveDateTime, NaiveTime, TimeZone};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Codex 会话元数据（来自 `~/.codex/state_5.sqlite` 与 `.codex-global-state.json` 只读查询）。
#[derive(Clone, Debug, Default)]
pub struct CodexThreadMeta {
    pub session_id: String,
    pub cwd: String,
    /// Codex Desktop 侧边栏与顶部真实显示的会话标题（`threads.name`）。
    pub display_name: Option<String>,
    /// `threads.title` 原始标题文本。
    pub raw_title: Option<String>,
    /// 所属项目名称（来自 `projects` / `project_roots` / `.codex-global-state.json` 或目录名）。
    pub project_name: Option<String>,
    /// 可用于 UIA 交叉核验的历史任务消息短指纹（脱敏、去除附件模板前缀）。
    pub message_fingerprints: Vec<String>,
    pub sandbox_policy: Option<String>,
    pub approval_mode: Option<String>,
    pub model: Option<String>,
    pub thread_source: Option<String>,
    pub updated_at: i64,
    /// `threads.source`（例如 `"vscode"` / `"exec"` / `"cli"`）。
    pub source: Option<String>,
    /// `threads.originator`（例如 `"Codex Desktop"` / `"codex_exec"`）。
    pub originator: Option<String>,
}

impl CodexThreadMeta {
    pub fn execution_mode(&self) -> CodexExecutionMode {
        CodexExecutionMode::infer_from_metadata(self.source.as_deref(), self.originator.as_deref())
    }

    /// 返回最可靠的真实展示会话标题（绝不返回空字符串或无意义的“Files pasted”模板头）。
    pub fn best_session_title(&self) -> Option<String> {
        if let Some(name) = self
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(name.to_string());
        }
        if let Some(raw) = self.raw_title.as_deref() {
            if let Some(clean) = extract_clean_title_from_raw(raw) {
                return Some(clean);
            }
        }
        None
    }
}

/// 从 Codex `threads.title` / `preview` / `first_user_message` 提取干净的标题或任务指纹片段（剥离粘贴模板前缀与路径）。
pub fn extract_clean_title_from_raw(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 处理 `# Files pasted by the user:\n\n## "# 真实标题 ...": C:\...` 格式
    if let Some(idx) = trimmed.find("## \"") {
        let rest = &trimmed[idx + 4..];
        let body = rest.split("\":").next().unwrap_or(rest);
        let first_line = body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .trim_start_matches('#')
            .trim();
        let short: String = first_line.chars().take(60).collect();
        if short.chars().count() >= 4 {
            return Some(short);
        }
    }
    let first_line = trimmed
        .lines()
        .map(str::trim)
        .find(|l| {
            if l.is_empty() {
                return false;
            }
            let bare = l.trim_start_matches('#').trim().to_ascii_lowercase();
            !bare.starts_with("files pasted")
                && !bare.starts_with("files mentioned by the user")
                && !bare.starts_with("files pasted by the user")
        })
        .unwrap_or("")
        .trim_start_matches('#')
        .trim();
    let short: String = first_line.chars().take(60).collect();
    if short.chars().count() >= 4 {
        Some(short)
    } else {
        None
    }
}

/// 从原始用户/任务消息中提取多个简短、稳定、去敏的消息指纹短语（用于 UIA 消息区交叉校验）。
pub fn extract_message_fingerprints(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let cleaned = system::redact_secrets(raw);
    if let Some(t) = extract_clean_title_from_raw(&cleaned) {
        // 按常见中文/英文标点切分，保留 4–28 字符的高区分度短语
        for seg in t.split(['：', ':', '，', ',', '、', '—', '-', '（', '(', '）', ')']) {
            let s = seg.trim().trim_matches('"').trim_matches('#').trim();
            let char_len = s.chars().count();
            if (4..=32).contains(&char_len)
                && !s.to_ascii_lowercase().starts_with("codex 任务")
                && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(s))
            {
                out.push(s.to_string());
                if out.len() >= 4 {
                    break;
                }
            }
        }
        if out.is_empty() && t.chars().count() >= 4 {
            out.push(t.chars().take(28).collect());
        }
    }
    out
}

/// 单个 Rollout JSONL 文件的增量读取游标。
#[derive(Default)]
struct RolloutCursor {
    offset: u64,
    session_id: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    source: Option<String>,
    originator: Option<String>,
    is_internal_guardian: bool,
    last_primary_resets_at: Option<f64>,
    last_primary_used_pct: Option<f64>,
    last_secondary_resets_at: Option<f64>,
    last_secondary_used_pct: Option<f64>,
    last_active_turn_id: Option<String>,
    initialized: bool,
}

impl RolloutCursor {
    fn execution_mode(&self) -> CodexExecutionMode {
        CodexExecutionMode::infer_from_metadata(self.source.as_deref(), self.originator.as_deref())
    }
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
                            let real_title = read_thread_meta(&self.codex_home, sid)
                                .and_then(|m| m.best_session_title());
                            out.push(AgentEventPayload {
                                agent: AgentKind::Codex,
                                session_id: sid.clone(),
                                event_name: "task_started".to_string(),
                                state: Some(TaskState::RunningReasoning),
                                source: DetectionSource::StructuredLog,
                                title: real_title,
                                cwd: cursor.cwd.clone(),
                                detail: Some("检测到正在进行的 Codex 会话".to_string()),
                                process_id: None,
                                background_pids: Vec::new(),
                                event_time: Some(now()),
                                quota_reset_at: None,
                                reset_time_source: None,
                                quota_window_kind: None,
                                error_message: None,
                                fully_idle: None,
                                model: cursor.model.clone(),
                                client_kind: Some(ResumeClientKind::Codex),
                                execution_mode: Some(cursor.execution_mode()),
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
                if let Some(mut ev) = process_rollout_value(cursor, &val) {
                    // 从源头持续刷新真实会话标题（应对 Codex 自动生成标题或用户改名），不把初始目录名当永久标题
                    if matches!(ev.event_name.as_str(), "task_started" | "task_complete")
                        || matches!(ev.state, Some(TaskState::QuotaExhausted))
                    {
                        if let Some(real_title) = read_thread_meta(&self.codex_home, &ev.session_id)
                            .and_then(|m| m.best_session_title())
                        {
                            ev.title = Some(real_title);
                        }
                    }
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
            if let Some(src) = payload.get("source").and_then(Value::as_str) {
                if !src.is_empty() {
                    cursor.source = Some(src.to_string());
                }
            }
            if let Some(orig) = payload.get("originator").and_then(Value::as_str) {
                if !orig.is_empty() {
                    cursor.originator = Some(orig.to_string());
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
                quota_window_kind: None,
                error_message: None,
                fully_idle: None,
                model: cursor.model.clone(),
                client_kind: Some(ResumeClientKind::Codex),
                execution_mode: Some(cursor.execution_mode()),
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
                quota_window_kind: None,
                error_message: None,
                fully_idle: None,
                model: cursor.model.clone(),
                client_kind: Some(ResumeClientKind::Codex),
                execution_mode: Some(cursor.execution_mode()),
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
                quota_window_kind: None,
                error_message: None,
                fully_idle: None,
                model: cursor.model.clone(),
                client_kind: Some(ResumeClientKind::Codex),
                execution_mode: Some(cursor.execution_mode()),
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

            let (quota_reset_at, reset_source, window_kind) = if is_quota {
                resolve_codex_reset_time(cursor, err_msg.as_deref(), ts)
            } else {
                (None, None, QuotaWindowKind::Unknown)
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
                quota_window_kind: is_quota.then_some(window_kind),
                error_message: err_msg,
                fully_idle: None,
                model: cursor.model.clone(),
                client_kind: Some(ResumeClientKind::Codex),
                execution_mode: Some(cursor.execution_mode()),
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
            quota_window_kind: None,
            error_message: None,
            fully_idle: None,
            model: cursor.model.clone(),
            client_kind: Some(ResumeClientKind::Codex),
            execution_mode: Some(cursor.execution_mode()),
        }),
        _ => None,
    }
}

fn resolve_codex_reset_time(
    cursor: &RolloutCursor,
    err_msg: Option<&str>,
    now_ts: f64,
) -> (Option<f64>, Option<ResetTimeSource>, QuotaWindowKind) {
    let primary_exhausted = cursor.last_primary_used_pct.is_some_and(|p| p >= 99.0);
    let secondary_exhausted = cursor.last_secondary_used_pct.is_some_and(|p| p >= 99.0);
    let pri_reset = cursor.last_primary_resets_at.filter(|&t| t > now_ts);
    let sec_reset = cursor.last_secondary_resets_at.filter(|&t| t > now_ts);
    let parsed_reset = err_msg
        .and_then(|m| parse_codex_try_again_time_at(m, now_ts))
        .filter(|&t| t > now_ts - 60.0);

    // 1. 两种额度均耗尽：必须等待较晚（通常是每周）的重置时间，绝不反复尝试 5 小时续跑
    if primary_exhausted && secondary_exhausted {
        let later = match (pri_reset, sec_reset, parsed_reset) {
            (Some(a), Some(b), Some(c)) => Some(a.max(b).max(c)),
            (Some(a), Some(b), None) => Some(a.max(b)),
            (None, Some(b), Some(c)) => Some(b.max(c)),
            (None, Some(b), None) => Some(b),
            (Some(a), None, Some(c)) => Some(a.max(c)),
            (Some(a), None, None) => Some(a),
            (None, None, Some(c)) => Some(c),
            (None, None, None) => None,
        };
        let src = if sec_reset.is_some() {
            ResetTimeSource::RateLimitTimestamp
        } else if parsed_reset.is_some() {
            ResetTimeSource::ErrorMessageParsed
        } else {
            ResetTimeSource::ConfiguredFallback
        };
        return (later, Some(src), QuotaWindowKind::Both);
    }

    // 2. 明确每周额度耗尽：等待每周重置时间，绝不回落到 5 小时窗口
    if secondary_exhausted {
        let reset = match (sec_reset, parsed_reset) {
            (Some(s), Some(p)) => Some(s.max(p)),
            (Some(s), None) => Some(s),
            (None, Some(p)) => Some(p),
            (None, None) => None,
        };
        let src = if sec_reset.is_some() {
            ResetTimeSource::RateLimitTimestamp
        } else if parsed_reset.is_some() {
            ResetTimeSource::ErrorMessageParsed
        } else {
            ResetTimeSource::ConfiguredFallback
        };
        return (reset, Some(src), QuotaWindowKind::Weekly);
    }

    // 3. 明确 5 小时额度耗尽或错误信息给出精确恢复时间（含 "try again at 8:58 AM." 与含日期格式）
    if let Some(parsed) = parsed_reset {
        let kind = if primary_exhausted {
            QuotaWindowKind::FiveHour
        } else if parsed - now_ts > 12.0 * 3600.0 {
            QuotaWindowKind::Weekly
        } else {
            QuotaWindowKind::FiveHour
        };
        return (
            Some(parsed),
            Some(ResetTimeSource::ErrorMessageParsed),
            kind,
        );
    }

    if primary_exhausted {
        if let Some(pri) = pri_reset {
            return (
                Some(pri),
                Some(ResetTimeSource::RateLimitTimestamp),
                QuotaWindowKind::FiveHour,
            );
        }
    }

    if let Some(pri) = pri_reset {
        return (
            Some(pri),
            Some(ResetTimeSource::RateLimitTimestamp),
            QuotaWindowKind::FiveHour,
        );
    }
    if let Some(sec) = sec_reset {
        return (
            Some(sec),
            Some(ResetTimeSource::RateLimitTimestamp),
            QuotaWindowKind::Weekly,
        );
    }

    let kind = if err_msg.is_some_and(|m| {
        let l = m.to_ascii_lowercase();
        l.contains("weekly") || l.contains("7 day") || l.contains("week")
    }) {
        QuotaWindowKind::Weekly
    } else if err_msg.is_some_and(|m| {
        let l = m.to_ascii_lowercase();
        l.contains("model") || l.contains("feature") || l.contains("unsupported")
    }) {
        QuotaWindowKind::Other
    } else {
        QuotaWindowKind::Unknown
    };
    (None, Some(ResetTimeSource::ConfiguredFallback), kind)
}

/// 解析 Codex 额度错误文案中的恢复时间，兼容：
/// - `... try again at Nov 28th, 2026 2:05 AM.`
/// - `... try again at 8:58 AM.`（仅时间，基于当前本地日期推算，若已过去则顺延至次日）
pub fn parse_codex_try_again_time(message: &str) -> Option<f64> {
    parse_codex_try_again_time_at(message, now())
}

pub fn parse_codex_try_again_time_at(message: &str, reference_now: f64) -> Option<f64> {
    let idx = message.to_ascii_lowercase().find("try again at ")?;
    let tail = message[idx + "try again at ".len()..]
        .trim()
        .trim_end_matches('.');
    // 去掉英文序数词后缀 (1st / 2nd / 3rd / 28th)
    let cleaned = strip_ordinal_suffix(tail);
    if let Ok(naive) = NaiveDateTime::parse_from_str(&cleaned, "%b %d, %Y %I:%M %p")
        .or_else(|_| NaiveDateTime::parse_from_str(&cleaned, "%B %d, %Y %I:%M %p"))
    {
        let local_dt = chrono::Local
            .from_local_datetime(&naive)
            .earliest()
            .or_else(|| chrono::Local.from_local_datetime(&naive).latest())?;
        return Some(local_dt.timestamp() as f64);
    }
    // 仅含时刻格式：例如 "8:58 AM" / "3:52 PM" / "08:58"
    if let Ok(time_only) = NaiveTime::parse_from_str(&cleaned, "%I:%M %p")
        .or_else(|_| NaiveTime::parse_from_str(&cleaned, "%H:%M"))
    {
        let ref_utc = chrono::DateTime::from_timestamp(reference_now.floor() as i64, 0)?;
        let ref_local = ref_utc.with_timezone(&chrono::Local);
        let mut candidate_date = ref_local.date_naive();
        let make_ts = |d: chrono::NaiveDate| -> Option<f64> {
            let ndt = d.and_time(time_only);
            let ldt = chrono::Local
                .from_local_datetime(&ndt)
                .earliest()
                .or_else(|| chrono::Local.from_local_datetime(&ndt).latest())?;
            Some(ldt.timestamp() as f64)
        };
        let mut ts = make_ts(candidate_date)?;
        if ts < reference_now - 300.0 {
            candidate_date = candidate_date.succ_opt()?;
            ts = make_ts(candidate_date)?;
        }
        return Some(ts);
    }
    None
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

/// 从 `~/.codex/state_5.sqlite` 及 `.codex-global-state.json` 以只读方式读取指定会话的权威标题、项目、工作目录与消息指纹。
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
            "SELECT id, cwd, sandbox_policy, approval_mode, model, thread_source, updated_at, source, originator, name, title, preview, project_id \
             FROM threads WHERE id = '{session_id}' LIMIT 1;"
        );
        let rows = system::winsqlite::query_rows(&db, &sql).ok()?;
        let row = rows.into_iter().next()?;
        let cwd = strip_verbatim_prefix(row.get(1).and_then(|v| v.as_deref()).unwrap_or(""));
        let display_name = row
            .get(9)
            .and_then(|v| v.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let raw_title = row
            .get(10)
            .and_then(|v| v.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let preview = row
            .get(11)
            .and_then(|v| v.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let project_id = row
            .get(12)
            .and_then(|v| v.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let project_name =
            resolve_codex_project_name(codex_home, &db, session_id, project_id.as_deref(), &cwd);

        let mut fingerprints = Vec::new();
        for txt in [preview.as_deref(), raw_title.as_deref()]
            .into_iter()
            .flatten()
        {
            for fp in extract_message_fingerprints(txt) {
                if !fingerprints
                    .iter()
                    .any(|x: &String| x.eq_ignore_ascii_case(&fp))
                {
                    fingerprints.push(fp);
                }
            }
        }
        if fingerprints.len() < 4 {
            if let Some(rollout) = find_rollout_file_for_session(codex_home, session_id) {
                for fp in extract_rollout_last_message_fingerprints(&rollout) {
                    if !fingerprints
                        .iter()
                        .any(|x: &String| x.eq_ignore_ascii_case(&fp))
                    {
                        fingerprints.push(fp);
                        if fingerprints.len() >= 6 {
                            break;
                        }
                    }
                }
            }
        }

        Some(CodexThreadMeta {
            session_id: row.first().and_then(|v| v.clone()).unwrap_or_default(),
            cwd,
            display_name,
            raw_title,
            project_name,
            message_fingerprints: fingerprints,
            sandbox_policy: row.get(2).and_then(|v| v.clone()),
            approval_mode: row.get(3).and_then(|v| v.clone()),
            model: row.get(4).and_then(|v| v.clone()),
            thread_source: row.get(5).and_then(|v| v.clone()),
            updated_at: row
                .get(6)
                .and_then(|v| v.as_deref())
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0),
            source: row.get(7).and_then(|v| v.clone()),
            originator: row.get(8).and_then(|v| v.clone()),
        })
    }
    #[cfg(not(windows))]
    {
        let _ = (codex_home, session_id);
        None
    }
}

#[cfg(windows)]
fn resolve_codex_project_name(
    codex_home: &Path,
    db: &Path,
    session_id: &str,
    project_id: Option<&str>,
    cwd: &str,
) -> Option<String> {
    // 1. 优先按 threads.project_id 查询 projects 表
    if let Some(pid) = project_id {
        if pid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            let sql = format!("SELECT name FROM projects WHERE id = '{pid}' LIMIT 1;");
            if let Ok(rows) = system::winsqlite::query_rows(db, &sql) {
                if let Some(name) = rows
                    .first()
                    .and_then(|r| r.first())
                    .and_then(|v| v.as_deref())
                {
                    let t = name.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
            }
        }
    }

    // 2. 查询 .codex-global-state.json 中的 thread-project-assignments + local-projects
    let gs_path = codex_home.join(".codex-global-state.json");
    if let Ok(bytes) = fs::read(&gs_path) {
        if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
            if let Some(assign) = val
                .get("thread-project-assignments")
                .and_then(|m| m.get(session_id))
                .and_then(|a| a.get("projectId"))
                .and_then(Value::as_str)
            {
                if let Some(name) = val
                    .get("local-projects")
                    .and_then(|lp| lp.get(assign))
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                {
                    let t = name.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
            }
            // 按 rootPaths 匹配 cwd
            let norm_cwd = cwd.trim_end_matches(['\\', '/']).to_ascii_lowercase();
            if !norm_cwd.is_empty() {
                if let Some(lp) = val.get("local-projects").and_then(Value::as_object) {
                    for proj in lp.values() {
                        let roots = proj.get("rootPaths").and_then(Value::as_array);
                        if let Some(arr) = roots {
                            let matched = arr.iter().filter_map(Value::as_str).any(|rp| {
                                let r = strip_verbatim_prefix(rp)
                                    .trim_end_matches(['\\', '/'])
                                    .to_ascii_lowercase();
                                !r.is_empty()
                                    && (norm_cwd == r
                                        || norm_cwd.ends_with(&format!(
                                            "\\{}",
                                            r.rsplit('\\').next().unwrap_or("")
                                        )))
                            });
                            if matched {
                                if let Some(name) = proj.get("name").and_then(Value::as_str) {
                                    let t = name.trim();
                                    if !t.is_empty() {
                                        return Some(t.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. 回退到 projects + project_roots 路径匹配
    if !cwd.trim().is_empty() {
        let norm_cwd = cwd.trim_end_matches(['\\', '/']).to_ascii_lowercase();
        if let Ok(rows) = system::winsqlite::query_rows(
            db,
            "SELECT p.name, r.path FROM projects p JOIN project_roots r ON p.id = r.project_id;",
        ) {
            for r in rows {
                let pname = r.first().and_then(|v| v.as_deref()).unwrap_or("").trim();
                let rpath =
                    strip_verbatim_prefix(r.get(1).and_then(|v| v.as_deref()).unwrap_or(""))
                        .trim_end_matches(['\\', '/'])
                        .to_ascii_lowercase();
                if !pname.is_empty() && !rpath.is_empty() && norm_cwd == rpath {
                    return Some(pname.to_string());
                }
            }
        }
    }

    // 4. 最后回退到工作目录名
    let folder = cwd
        .trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .trim();
    (!folder.is_empty()).then(|| folder.to_string())
}

/// 从 rollout JSONL 末尾提取最近一条非空任务消息短指纹（脱敏，绝不保存完整敏感内容）。
fn extract_rollout_last_message_fingerprints(rollout_path: &Path) -> Vec<String> {
    let Ok(file) = File::open(rollout_path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut last_user_text: Option<String> = None;
    for line in reader.lines().map_while(Result::ok) {
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let payload = val.get("payload").unwrap_or(&Value::Null);
        let ptype = payload.get("type").and_then(Value::as_str).unwrap_or("");
        if ptype == "user_message" || ptype == "message" {
            let role = payload.get("role").and_then(Value::as_str).unwrap_or("");
            if ptype == "user_message" || role == "user" {
                let txt = payload
                    .get("message")
                    .or_else(|| payload.get("text"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        payload
                            .get("content")
                            .and_then(Value::as_array)
                            .and_then(|a| a.first())
                            .and_then(|c| c.get("text"))
                            .and_then(Value::as_str)
                    });
                if let Some(t) = txt.map(str::trim).filter(|s| s.chars().count() >= 6) {
                    last_user_text = Some(t.to_string());
                }
            }
        }
    }
    last_user_text
        .as_deref()
        .map(extract_message_fingerprints)
        .unwrap_or_default()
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

    pub fn exhausted_window_kind(&self) -> QuotaWindowKind {
        let pri = self.primary_used_percent.is_some_and(|p| p >= 99.5);
        let sec = self.secondary_used_percent.is_some_and(|p| p >= 99.5);
        match (pri, sec) {
            (true, true) => QuotaWindowKind::Both,
            (false, true) => QuotaWindowKind::Weekly,
            (true, false) => QuotaWindowKind::FiveHour,
            (false, false) => QuotaWindowKind::Unknown,
        }
    }

    /// 若每周额度已耗尽（无论 5 小时是否耗尽），必须等待每周重置时间（取较晚者），绝不反复尝试 5 小时窗口。
    pub fn next_reset_at(&self, now_ts: f64) -> Option<f64> {
        let pri_ex = self.primary_used_percent.is_some_and(|p| p >= 99.5);
        let sec_ex = self.secondary_used_percent.is_some_and(|p| p >= 99.5);
        let pri = self.primary_resets_at.filter(|&t| t > now_ts);
        let sec = self.secondary_resets_at.filter(|&t| t > now_ts);
        match (pri_ex, sec_ex) {
            (true, true) => match (pri, sec) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (None, Some(b)) => Some(b),
                (Some(a), None) => Some(a),
                (None, None) => None,
            },
            (false, true) => sec,
            (true, false) => pri,
            (false, false) => None,
        }
    }
}

/// Codex Thread 写入锁路径（`~/.codex/thread-writer-locks/<session_id>.lock`）。
pub fn thread_writer_lock_path(codex_home: &Path, session_id: &str) -> PathBuf {
    codex_home
        .join("thread-writer-locks")
        .join(format!("{session_id}.lock"))
}

/// 检查指定 Codex Thread 的真实 OS 写入锁持有状态与持有进程归属。
pub fn inspect_codex_thread_lock(
    codex_home: &Path,
    session_id: &str,
) -> system::WriterLockInspection {
    let lock_path = thread_writer_lock_path(codex_home, session_id);
    system::inspect_thread_writer_lock(&lock_path)
}

/// 检查本机是否存在官方 App Server 控制 socket（Codex Desktop 默认使用私有 stdio，不会暴露此 socket）。
/// 绝不猜测内部协议，仅用于判断是否具备官方可复用通道。
pub fn detect_official_app_server_socket(codex_home: &Path) -> Option<PathBuf> {
    let sock = codex_home
        .join("app-server-control")
        .join("app-server-control.sock");
    sock.exists().then_some(sock)
}

/// 探测本机 `codex.exe --version` 输出（用于持久化审计与事件解析兼容性核查）。
pub fn detect_codex_cli_version(bin: &Path) -> Option<String> {
    let out = system::no_window_command(&bin.to_string_lossy())
        .arg("--version")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = system::decode_windows_output(&out.stdout)
        .trim()
        .to_string();
    (!text.is_empty()).then_some(text)
}

/// 恢复前对原 Thread 的安全/幂等状态核查结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadPreflightStatus {
    /// 原会话存在且未完成、无待审批、未自行恢复 -> 可进入恢复流程。
    ReadyToResume { completed_steps: Vec<String> },
    /// 原会话已从 state_5.sqlite 和 rollout 中消失。
    ThreadNotFound,
    /// 在中断时间之后该会话已正常完成（`task_complete` 且无错误），绝不重复执行。
    AlreadyCompleted,
    /// 原客户端已自行继续执行该会话。
    AlreadyActiveOrResumed,
    /// 原会话存在待人工审批的操作，必须挂起等待人工批准。
    PendingApproval(String),
}

/// 恢复前检查 `~/.codex/state_5.sqlite` 与对应 rollout JSONL：
/// 确认 Thread 存在、未在中断后自行完成、无未决人工审批、未由原客户端自行恢复。
pub fn inspect_thread_preflight(
    codex_home: &Path,
    session_id: &str,
    interrupted_at: f64,
) -> ThreadPreflightStatus {
    let meta = read_thread_meta(codex_home, session_id);
    let rollout_path = find_rollout_file_for_session(codex_home, session_id);

    if meta.is_none() && rollout_path.is_none() {
        // 若 state_5.sqlite 文件本身存在却查无此 thread 且无 rollout，则认定 Thread 不存在
        if codex_home.join("state_5.sqlite").is_file() {
            return ThreadPreflightStatus::ThreadNotFound;
        }
    }

    let mut completed_steps = Vec::new();
    let mut saw_completed_after_interrupt = false;
    let mut saw_active_after_interrupt = false;
    let mut pending_approval_detail: Option<String> = None;

    if let Some(path) = rollout_path {
        if let Ok(file) = File::open(&path) {
            let reader = BufReader::new(file);
            for line in reader.lines().map_while(Result::ok) {
                let Ok(val) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let ts = val
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(parse_rfc3339)
                    .unwrap_or(0.0);
                let top_type = val.get("type").and_then(Value::as_str).unwrap_or("");
                let payload = val.get("payload").and_then(Value::as_object);

                // 记录近期已执行工具作为检查点摘要
                if top_type == "response_item" {
                    if let Some(p) = payload {
                        let pt = p.get("type").and_then(Value::as_str).unwrap_or("");
                        if matches!(pt, "custom_tool_call" | "function_call") {
                            if let Some(name) = p.get("name").and_then(Value::as_str) {
                                if completed_steps.len() < 12 {
                                    completed_steps.push(name.to_string());
                                }
                            }
                        }
                    }
                }

                if ts <= interrupted_at + 1.0 {
                    continue;
                }

                if top_type == "event_msg" {
                    if let Some(p) = payload {
                        match p.get("type").and_then(Value::as_str) {
                            Some("task_started") => {
                                saw_active_after_interrupt = true;
                                pending_approval_detail = None;
                            }
                            Some("task_complete") => {
                                let err_obj = p.get("error").and_then(Value::as_object);
                                let err_msg = err_obj
                                    .and_then(|e| e.get("message"))
                                    .and_then(Value::as_str);
                                let err_info = err_obj
                                    .and_then(|e| e.get("codex_error_info"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                if err_obj.is_none() || (err_info.is_empty() && err_msg.is_none()) {
                                    saw_completed_after_interrupt = true;
                                    saw_active_after_interrupt = false;
                                    pending_approval_detail = None;
                                } else {
                                    saw_active_after_interrupt = false;
                                }
                            }
                            Some("turn_aborted") => {
                                saw_active_after_interrupt = false;
                                pending_approval_detail = None;
                            }
                            Some(
                                "approval_requested"
                                | "exec_approval_request"
                                | "patch_approval_request"
                                | "waiting_approval",
                            ) => {
                                let detail = p
                                    .get("reason")
                                    .or_else(|| p.get("command"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("存在等待人工审批的高风险操作")
                                    .to_string();
                                pending_approval_detail = Some(detail);
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    if let Some(detail) = pending_approval_detail {
        return ThreadPreflightStatus::PendingApproval(detail);
    }
    if saw_completed_after_interrupt {
        return ThreadPreflightStatus::AlreadyCompleted;
    }
    if saw_active_after_interrupt {
        return ThreadPreflightStatus::AlreadyActiveOrResumed;
    }
    if let Some(m) = meta {
        if (m.updated_at as f64) > interrupted_at + 15.0 {
            return ThreadPreflightStatus::AlreadyActiveOrResumed;
        }
    }
    ThreadPreflightStatus::ReadyToResume { completed_steps }
}

fn find_rollout_file_for_session(codex_home: &Path, session_id: &str) -> Option<PathBuf> {
    let sessions_dir = codex_home.join("sessions");
    if !sessions_dir.is_dir() {
        return None;
    }
    let mut found = None;
    find_rollout_recursive(&sessions_dir, session_id, &mut found);
    found
}

fn find_rollout_recursive(dir: &Path, session_id: &str, out: &mut Option<PathBuf>) {
    if out.is_some() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.is_some() {
            return;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            find_rollout_recursive(&path, session_id, out);
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                if name.contains(session_id) {
                    *out = Some(path);
                    return;
                }
            }
        }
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
            "-w",
            "\n__HTTP_STATUS__:%{http_code}",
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
        return Err("查询 ChatGPT 额度接口网络失败".to_string());
    }
    let raw_out = String::from_utf8_lossy(&output.stdout);
    let (json_part, http_code) = match raw_out.rsplit_once("\n__HTTP_STATUS__:") {
        Some((body_s, code_s)) => (body_s, code_s.trim().parse::<u16>().unwrap_or(0)),
        None => (raw_out.as_ref(), 200),
    };
    if http_code == 401 {
        return Err("HTTP 401 Unauthorized: Codex 登录态已过期".to_string());
    }
    if http_code == 403 {
        return Err("HTTP 403 Forbidden: Codex 账户权限受限".to_string());
    }
    if http_code == 429 {
        return Err("HTTP 429 Too Many Requests: 额度接口限流".to_string());
    }
    if !(200..300).contains(&http_code) && http_code != 0 {
        return Err(format!("HTTP {http_code}: 查询 ChatGPT 额度接口异常"));
    }
    let body: Value = serde_json::from_str(json_part).map_err(|_| "额度响应非 JSON".to_string())?;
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
