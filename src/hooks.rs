//! Codex 与 Antigravity 官方生命周期 Hooks 的安全安装、合并、备份、修复、卸载与事件分发。
//! - Codex Hooks 结构复用自 Barista (`rust/barista/src/hooks.rs`, Copyright (c) 2026 Connor Bescos, MIT License)
//! - 新增 Antigravity 2.0 原生 `~/.gemini/config/hooks.json` 命名 Hook 接入（绝不自动批准工具权限）

use crate::ipc::{default_pipe_path, ControlClient};
use crate::models::*;
use crate::registry::is_quota_error_message;
use crate::system;
use serde_json::{json, Map, Value};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// 支持官方 Hooks 的客户端。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookClient {
    Codex,
    Antigravity,
}

pub const CODEX_EVENTS: [&str; 6] = [
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Stop",
    "SessionEnd",
];
const CODEX_TOOL_EVENTS: [&str; 2] = ["PreToolUse", "PostToolUse"];

/// Antigravity 2.0 官方 Hooks（有意不包含 PreToolUse，绝不介入或自动放行工具审批）。
pub const ANTIGRAVITY_HOOK_KEY: &str = "agent-awake";
pub const ANTIGRAVITY_EVENTS: [&str; 5] = [
    "SessionStart",
    "PreInvocation",
    "PostToolUse",
    "PostInvocation",
    "Stop",
];

pub const CODEX_FILE_DESCRIPTION: &str =
    "Agent Awake keeps Windows awake while Codex runs tasks and releases sleep when idle.";

impl HookClient {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "codex" => Some(Self::Codex),
            "antigravity" | "agy" => Some(Self::Antigravity),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    pub fn default_hooks_path(self) -> PathBuf {
        let home = dirs::home_dir().unwrap_or_default();
        match self {
            Self::Codex => {
                let base = std::env::var_os("CODEX_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".codex"));
                base.join("hooks.json")
            }
            Self::Antigravity => home.join(".gemini").join("config").join("hooks.json"),
        }
    }

    pub fn codex_status_message(event: &str) -> Option<&'static str> {
        match event {
            "UserPromptSubmit" => Some("Agent Awake: 任务开始，阻止 Windows 自动睡眠"),
            "PreToolUse" => Some("Agent Awake: 工具调用期间保持系统唤醒"),
            "PostToolUse" => Some("Agent Awake: 刷新任务活跃状态"),
            "PermissionRequest" => Some("Agent Awake: 等待用户确认期间保持唤醒"),
            "Stop" => Some("Agent Awake: 任务结束，30 秒复核后恢复自动睡眠"),
            "SessionEnd" => Some("Agent Awake: 结束会话防睡眠保护"),
            _ => None,
        }
    }

    fn timeout_secs(self, event: &str) -> i64 {
        if self == Self::Codex && event == "SessionEnd" {
            3 // Codex 限制 SessionEnd 最大超时 3 秒
        } else {
            10
        }
    }
}

/// 生成跨 cmd.exe / Git Bash 安全的 Hook 命令串。
pub fn hook_command(cli_path: &str, client: HookClient) -> String {
    let normalized = cli_path.replace('\\', "/");
    format!("\"{normalized}\" hook --agent {}", client.name())
}

/// 严格判断一条 Hook 命令是否由 Agent Awake 写入（防止误删用户自己的 Hook）。
pub fn is_our_command(command: &str) -> bool {
    let suffix = if command.ends_with(" hook --agent codex") {
        " hook --agent codex"
    } else if command.ends_with(" hook --agent antigravity") {
        " hook --agent antigravity"
    } else {
        return false;
    };
    let exe_part = &command[..command.len() - suffix.len()];
    let unwrapped = exe_part
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(exe_part);
    if unwrapped.contains('"') {
        return false;
    }
    let name = unwrapped.rsplit(['/', '\\']).next().unwrap_or("");
    matches!(
        name.to_ascii_lowercase().as_str(),
        "agent-awake" | "agent-awake.exe"
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookInstallState {
    Installed,
    NeedsRepair(String),
    NotInstalled,
}

/// 检查指定客户端的 Hooks 安装完整性。
pub fn status(
    cli_path: &str,
    client: HookClient,
    override_path: Option<&Path>,
) -> HookInstallState {
    let path = override_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| client.default_hooks_path());
    let Ok(root) = read_json_object(&path) else {
        return HookInstallState::NotInstalled;
    };
    let expected = hook_command(cli_path, client);

    match client {
        HookClient::Codex => {
            let Some(hooks) = root.get("hooks").and_then(Value::as_object) else {
                return HookInstallState::NotInstalled;
            };
            let mut any_ours = false;
            let mut missing_or_stale = Vec::new();
            for event in CODEX_EVENTS {
                let mut matched_expected = false;
                for group in hooks
                    .get(event)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    for entry in group
                        .get("hooks")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if let Some(cmd) = entry.get("command").and_then(Value::as_str) {
                            if is_our_command(cmd) {
                                any_ours = true;
                                let matcher_ok = !CODEX_TOOL_EVENTS.contains(&event)
                                    || group.get("matcher").and_then(Value::as_str) == Some("*");
                                if cmd == expected && matcher_ok {
                                    matched_expected = true;
                                }
                            }
                        }
                    }
                }
                if !matched_expected {
                    missing_or_stale.push(event);
                }
            }
            if !any_ours {
                HookInstallState::NotInstalled
            } else if missing_or_stale.is_empty() {
                HookInstallState::Installed
            } else {
                HookInstallState::NeedsRepair(format!(
                    "缺少或路径变更: {}",
                    missing_or_stale.join(", ")
                ))
            }
        }
        HookClient::Antigravity => {
            let Some(block) = root.get(ANTIGRAVITY_HOOK_KEY).and_then(Value::as_object) else {
                return HookInstallState::NotInstalled;
            };
            if block.get("enabled").and_then(Value::as_bool) == Some(false) {
                return HookInstallState::NeedsRepair("Hook 已被禁用 (enabled=false)".to_string());
            }
            let mut missing = Vec::new();
            for event in ANTIGRAVITY_EVENTS {
                let ok = if event == "PostToolUse" {
                    block
                        .get(event)
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .any(|g| {
                            g.get("matcher").and_then(Value::as_str) == Some("*")
                                && g.get("hooks")
                                    .and_then(Value::as_array)
                                    .into_iter()
                                    .flatten()
                                    .any(|h| {
                                        h.get("command").and_then(Value::as_str)
                                            == Some(expected.as_str())
                                    })
                        })
                } else {
                    block
                        .get(event)
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .any(|h| {
                            h.get("command").and_then(Value::as_str) == Some(expected.as_str())
                        })
                };
                if !ok {
                    missing.push(event);
                }
            }
            if missing.is_empty() {
                HookInstallState::Installed
            } else {
                HookInstallState::NeedsRepair(format!("缺少或路径变更: {}", missing.join(", ")))
            }
        }
    }
}

/// 安全安装或修复 Hooks：保留用户原有所有条目，写入前自动备份至 `.agent-awake-backup`。
pub fn install(
    cli_path: &str,
    client: HookClient,
    override_path: Option<&Path>,
) -> AppResult<PathBuf> {
    let path = override_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| client.default_hooks_path());
    let mut root = read_json_object(&path)?;
    let cmd = hook_command(cli_path, client);

    match client {
        HookClient::Codex => {
            let existing = root
                .get("hooks")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let mut hooks = remove_our_codex_entries(&existing);
            for event in CODEX_EVENTS {
                let mut handler = json!({
                    "type": "command",
                    "command": cmd,
                    "timeout": client.timeout_secs(event),
                });
                if let Some(msg) = HookClient::codex_status_message(event) {
                    handler["statusMessage"] = json!(msg);
                }
                let mut group = json!({ "hooks": [handler] });
                if CODEX_TOOL_EVENTS.contains(&event) {
                    group["matcher"] = json!("*");
                }
                let mut groups = hooks
                    .get(event)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                groups.push(group);
                hooks.insert(event.to_string(), Value::Array(groups));
            }
            if !root.contains_key("description") && root.keys().all(|k| k == "hooks") {
                root.insert("description".to_string(), json!(CODEX_FILE_DESCRIPTION));
            }
            root.insert("hooks".to_string(), Value::Object(hooks));
        }
        HookClient::Antigravity => {
            // Antigravity 2.0 顶层按命名键合并，使用专属键 `agent-awake` 绝不干扰用户其它 Hook。
            let handler = |event: &str| {
                json!({
                    "type": "command",
                    "command": cmd,
                    "timeout": client.timeout_secs(event),
                })
            };
            let block = json!({
                "enabled": true,
                "SessionStart": [handler("SessionStart")],
                "PreInvocation": [handler("PreInvocation")],
                "PostToolUse": [{
                    "matcher": "*",
                    "hooks": [handler("PostToolUse")]
                }],
                "PostInvocation": [handler("PostInvocation")],
                "Stop": [handler("Stop")]
            });
            root.insert(ANTIGRAVITY_HOOK_KEY.to_string(), block);
        }
    }

    write_json_with_backup(&path, &root)?;
    Ok(path)
}

/// 安全卸载 Hooks：仅移除本程序条目，保留用户原有 Hooks 与设置。
pub fn uninstall(client: HookClient, override_path: Option<&Path>) -> AppResult<PathBuf> {
    let path = override_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| client.default_hooks_path());
    if !path.exists() {
        return Ok(path);
    }
    let mut root = read_json_object(&path)?;

    match client {
        HookClient::Codex => {
            if let Some(existing) = root.get("hooks").and_then(Value::as_object).cloned() {
                let kept = remove_our_codex_entries(&existing);
                if kept.is_empty() {
                    root.insert("hooks".to_string(), json!({}));
                } else {
                    root.insert("hooks".to_string(), Value::Object(kept));
                }
            }
            if root.get("description").and_then(Value::as_str) == Some(CODEX_FILE_DESCRIPTION) {
                root.remove("description");
            }
        }
        HookClient::Antigravity => {
            root.remove(ANTIGRAVITY_HOOK_KEY);
        }
    }

    write_json_with_backup(&path, &root)?;
    Ok(path)
}

fn remove_our_codex_entries(hooks: &Map<String, Value>) -> Map<String, Value> {
    let mut out = hooks.clone();
    for (event, val) in hooks {
        let Some(groups) = val.as_array() else {
            continue;
        };
        let kept: Vec<Value> = groups
            .iter()
            .filter_map(|group| {
                let Some(entries) = group.get("hooks").and_then(Value::as_array) else {
                    return Some(group.clone());
                };
                let rem: Vec<Value> = entries
                    .iter()
                    .filter(|h| {
                        !is_our_command(h.get("command").and_then(Value::as_str).unwrap_or(""))
                    })
                    .cloned()
                    .collect();
                if rem.is_empty() {
                    None
                } else {
                    let mut copy = group.clone();
                    copy["hooks"] = Value::Array(rem);
                    Some(copy)
                }
            })
            .collect();
        if kept.is_empty() {
            out.remove(event);
        } else {
            out.insert(event.clone(), Value::Array(kept));
        }
    }
    out
}

fn read_json_object(path: &Path) -> AppResult<Map<String, Value>> {
    if !path.exists() {
        return Ok(Map::new());
    }
    let bytes = fs::read(path)?;
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(AppError::msg(format!(
            "{} 不是合法 JSON 对象，已拒绝覆盖以保护现有配置",
            path.display()
        ))),
    }
}

fn write_json_with_backup(path: &Path, root: &Map<String, Value>) -> AppResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.exists() {
        let mut bak = path.as_os_str().to_owned();
        bak.push(".agent-awake-backup");
        let bak_path = PathBuf::from(bak);
        // 首次备份保留最原始用户配置，后续写入更新 latest 备份
        if !bak_path.exists() {
            let _ = fs::copy(path, &bak_path);
        } else {
            let mut latest = path.as_os_str().to_owned();
            latest.push(".agent-awake-latest.bak");
            let _ = fs::copy(path, PathBuf::from(latest));
        }
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(root.clone()))
        .map_err(|e| AppError::msg(e.to_string()))?;
    text.push('\n');
    write_atomically(path, text.as_bytes())
}

/// 从 Hook stdin JSON 解析并上报事件到守护进程；严格遵循各客户端 stdout 协议并永远退出 0，不阻塞 Agent。
pub fn handle_hook_stdin(client: HookClient, pipe_override: Option<&str>) {
    let mut buf = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut buf);
    let parsed: Option<Value> = serde_json::from_slice(&buf).ok();

    let mut is_codex_stop = false;
    if let Some(ref val) = parsed {
        if let Some(payload) = parse_hook_payload(client, val, system::agent_process_id()) {
            if client == HookClient::Codex && payload.event_name == "Stop" {
                is_codex_stop = true;
            }
            let pipe = pipe_override
                .map(String::from)
                .unwrap_or_else(default_pipe_path);
            let req = ControlRequest {
                event: Some(payload),
                ..ControlRequest::simple(ControlAction::ReportEvent)
            };
            let _ = ControlClient::new(pipe).send(&req);
        }
    }

    // 输出协议响应：
    // - Codex Stop 要求输出 `{}`
    // - Antigravity 所有非 PreToolUse Hook 输出 `{}`
    match client {
        HookClient::Codex => {
            if is_codex_stop {
                println!("{{}}");
            }
        }
        HookClient::Antigravity => {
            println!("{{}}");
        }
    }
}

/// 将 Codex 或 Antigravity 的原始 stdin JSON 转换为统一的 `AgentEventPayload`（纯函数便于单元测试）。
pub fn parse_hook_payload(
    client: HookClient,
    val: &Value,
    agent_pid: Option<i32>,
) -> Option<AgentEventPayload> {
    match client {
        HookClient::Codex => {
            let event_name = val
                .get("hook_event_name")
                .and_then(Value::as_str)?
                .to_string();
            let session_id = val
                .get("session_id")
                .or_else(|| val.get("thread_id"))
                .and_then(Value::as_str)?
                .to_string();
            let cwd = val
                .get("cwd")
                .and_then(Value::as_str)
                .map(strip_verbatim_prefix);
            let tool_cmd = extract_tool_command(val);
            let is_ssh = tool_cmd.as_deref().is_some_and(system::is_ssh_command_text)
                || agent_pid.is_some_and(system::has_ssh_descendant);
            let error_message = val.get("error").and_then(|e| {
                e.as_str()
                    .map(String::from)
                    .or_else(|| e.get("message").and_then(Value::as_str).map(String::from))
            });
            let state = match event_name.as_str() {
                "PermissionRequest" => Some(TaskState::WaitingUserApproval),
                "PreToolUse" | "PostToolUse" => {
                    if is_ssh {
                        Some(TaskState::RunningRemoteSsh)
                    } else {
                        Some(TaskState::RunningTool)
                    }
                }
                "UserPromptSubmit" => Some(TaskState::RunningReasoning),
                "Stop" | "SessionEnd" => {
                    if error_message.as_deref().is_some_and(is_quota_error_message) {
                        Some(TaskState::QuotaExhausted)
                    } else {
                        Some(TaskState::Completed)
                    }
                }
                _ => None,
            };
            Some(AgentEventPayload {
                agent: AgentKind::Codex,
                session_id,
                event_name,
                state,
                source: DetectionSource::ReliableHook,
                title: None,
                cwd,
                detail: tool_cmd,
                process_id: agent_pid,
                background_pids: Vec::new(),
                event_time: Some(now()),
                quota_reset_at: None,
                reset_time_source: None,
                quota_window_kind: None,
                error_message,
                fully_idle: None,
                model: val.get("model").and_then(Value::as_str).map(String::from),
                client_kind: Some(ResumeClientKind::Codex),
                execution_mode: None,
            })
        }
        HookClient::Antigravity => {
            let event_name = val
                .get("hookEventName")
                .and_then(Value::as_str)?
                .to_string();
            let session_id = val
                .get("conversationId")
                .and_then(Value::as_str)?
                .to_string();
            let cwd = val
                .get("cwd")
                .and_then(Value::as_str)
                .or_else(|| {
                    val.get("workspacePaths")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(Value::as_str)
                })
                .map(strip_verbatim_prefix);
            let transcript = val
                .get("transcriptPath")
                .and_then(Value::as_str)
                .unwrap_or("");
            let client_kind = if transcript.replace('\\', "/").contains("antigravity-cli/") {
                ResumeClientKind::AntigravityCli
            } else {
                ResumeClientKind::AntigravityDesktop
            };
            let tool_cmd = extract_tool_command(val);
            let is_ssh = tool_cmd.as_deref().is_some_and(system::is_ssh_command_text)
                || agent_pid.is_some_and(system::has_ssh_descendant);
            let error_msg = val
                .get("error")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let term_reason = val
                .get("terminationReason")
                .and_then(Value::as_str)
                .unwrap_or("");
            let fully_idle = val.get("fullyIdle").and_then(Value::as_bool);

            let state = match event_name.as_str() {
                "SessionStart" | "PreInvocation" | "PostInvocation" => {
                    Some(TaskState::RunningReasoning)
                }
                "PostToolUse" => {
                    if is_ssh {
                        Some(TaskState::RunningRemoteSsh)
                    } else {
                        Some(TaskState::RunningTool)
                    }
                }
                "Stop" => {
                    if term_reason == "USER_CANCELED" {
                        Some(TaskState::Canceled)
                    } else if term_reason == "ERROR"
                        && error_msg.as_deref().is_some_and(is_quota_error_message)
                    {
                        Some(TaskState::QuotaExhausted)
                    } else if fully_idle == Some(false) {
                        Some(TaskState::BackgroundSubtask)
                    } else {
                        Some(TaskState::Completed)
                    }
                }
                _ => None,
            };

            Some(AgentEventPayload {
                agent: AgentKind::Antigravity,
                session_id,
                event_name,
                state,
                source: DetectionSource::ReliableHook,
                title: None,
                cwd,
                detail: tool_cmd
                    .or_else(|| (!term_reason.is_empty()).then(|| term_reason.to_string())),
                process_id: agent_pid,
                background_pids: Vec::new(),
                event_time: Some(now()),
                quota_reset_at: None,
                reset_time_source: None,
                quota_window_kind: None,
                error_message: error_msg,
                fully_idle,
                model: val
                    .get("modelName")
                    .and_then(Value::as_str)
                    .map(String::from),
                client_kind: Some(client_kind),
                execution_mode: None,
            })
        }
    }
}

fn extract_tool_command(val: &Value) -> Option<String> {
    if let Some(cmd) = val
        .get("toolCall")
        .and_then(|t| t.get("args"))
        .and_then(|a| a.get("CommandLine").or_else(|| a.get("command")))
        .and_then(Value::as_str)
    {
        return Some(cmd.to_string());
    }
    if let Some(cmd) = val
        .get("tool_input")
        .and_then(|a| a.get("command").or_else(|| a.get("cmd")))
        .and_then(Value::as_str)
    {
        return Some(cmd.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_hooks_install_merge_repair_uninstall_preserves_user_hooks() {
        let dir = std::env::temp_dir().join(format!("agent-awake-hooks-codex-{}", new_id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hooks.json");
        let user_existing = json!({
            "hooks": {
                "Stop": [{"hooks": [{"type": "command", "command": "echo user-stop"}]}]
            }
        });
        fs::write(&file, serde_json::to_string_pretty(&user_existing).unwrap()).unwrap();

        let cli = "C:/Tools/AgentAwake/agent-awake.exe";
        install(cli, HookClient::Codex, Some(&file)).unwrap();
        assert_eq!(
            status(cli, HookClient::Codex, Some(&file)),
            HookInstallState::Installed
        );
        // 换路径后应报告 NeedsRepair
        assert!(matches!(
            status("D:/Other/agent-awake.exe", HookClient::Codex, Some(&file)),
            HookInstallState::NeedsRepair(_)
        ));
        // 备份文件已创建
        assert!(dir.join("hooks.json.agent-awake-backup").exists());

        // 卸载后完整保留用户的 Stop hook
        uninstall(HookClient::Codex, Some(&file)).unwrap();
        assert_eq!(
            status(cli, HookClient::Codex, Some(&file)),
            HookInstallState::NotInstalled
        );
        let after: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            after["hooks"]["Stop"][0]["hooks"][0]["command"],
            "echo user-stop"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn antigravity_hooks_install_and_uninstall_preserve_other_named_hooks() {
        let dir = std::env::temp_dir().join(format!("agent-awake-hooks-agy-{}", new_id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hooks.json");
        let existing = json!({
            "my-linter": {
                "PostToolUse": [{"matcher": "run_command", "hooks": [{"type": "command", "command": "lint.cmd"}]}]
            }
        });
        fs::write(&file, serde_json::to_string_pretty(&existing).unwrap()).unwrap();

        let cli = "C:/Tools/AgentAwake/agent-awake.exe";
        install(cli, HookClient::Antigravity, Some(&file)).unwrap();
        assert_eq!(
            status(cli, HookClient::Antigravity, Some(&file)),
            HookInstallState::Installed
        );
        let merged: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        // 确认未注入 PreToolUse（不干涉工具权限审批）
        assert!(merged[ANTIGRAVITY_HOOK_KEY].get("PreToolUse").is_none());
        assert!(merged.get("my-linter").is_some());

        uninstall(HookClient::Antigravity, Some(&file)).unwrap();
        let after: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(after, existing);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_antigravity_stop_quota_and_background_states() {
        let bg_stop = json!({
            "hookEventName": "Stop",
            "conversationId": "conv-1",
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": false,
            "cwd": "E:/Proj",
            "transcriptPath": "C:/Users/me/.gemini/antigravity/brain/conv-1/transcript.jsonl"
        });
        let p = parse_hook_payload(HookClient::Antigravity, &bg_stop, None).unwrap();
        assert_eq!(p.state, Some(TaskState::BackgroundSubtask));
        assert_eq!(p.client_kind, Some(ResumeClientKind::AntigravityDesktop));

        let quota_stop = json!({
            "hookEventName": "Stop",
            "conversationId": "conv-2",
            "terminationReason": "ERROR",
            "error": "RESOURCE_EXHAUSTED: quota exceeded",
            "fullyIdle": true,
            "cwd": "E:/Proj",
            "transcriptPath": "C:/Users/me/.gemini/antigravity-cli/brain/conv-2/transcript.jsonl"
        });
        let p2 = parse_hook_payload(HookClient::Antigravity, &quota_stop, None).unwrap();
        assert_eq!(p2.state, Some(TaskState::QuotaExhausted));
        assert_eq!(p2.client_kind, Some(ResumeClientKind::AntigravityCli));

        let cancel_stop = json!({
            "hookEventName": "Stop",
            "conversationId": "conv-3",
            "terminationReason": "USER_CANCELED",
            "fullyIdle": true
        });
        let p3 = parse_hook_payload(HookClient::Antigravity, &cancel_stop, None).unwrap();
        assert_eq!(p3.state, Some(TaskState::Canceled));
    }
}
