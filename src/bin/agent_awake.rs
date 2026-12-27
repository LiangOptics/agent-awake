//! `agent-awake.exe` 轻量 CLI / Hook 入口 / MCP 服务器 / 计划任务触发器 / 诊断工具。

use agent_awake::hooks::{self, HookClient, HookInstallState};
use agent_awake::ipc::{default_pipe_path, ControlClient};
use agent_awake::mcp::McpServer;
use agent_awake::models::*;
use agent_awake::scheduler::{WakeScheduler, WindowsTaskScheduler};
use agent_awake::system;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("agent-awake {VERSION}");
        return;
    }

    let pipe = flag_value(&args, "--pipe").unwrap_or_else(default_pipe_path);
    let json_mode = args.iter().any(|a| a == "--json");

    match args[0].as_str() {
        "hook" => {
            let agent_name = flag_value(&args, "--agent").unwrap_or_else(|| "codex".to_string());
            if let Some(client) = HookClient::parse(&agent_name) {
                hooks::handle_hook_stdin(client, Some(&pipe));
            }
        }
        "mcp" => {
            McpServer { pipe_path: pipe }.run();
        }
        "hooks" => cmd_hooks(&args[1..]),
        "status" => cmd_status(&pipe, json_mode),
        "pause" => cmd_pause(&args[1..], &pipe),
        "hold" => cmd_hold(&args[1..], &pipe),
        "resume" => cmd_resume(&args[1..], &pipe, json_mode),
        "resume-tick" => cmd_resume_tick(&args[1..], &pipe),
        "uia-audit" => cmd_uia_audit(&args[1..], &pipe, json_mode),
        "logs" => cmd_logs(&args[1..], &pipe),
        "autostart" => cmd_autostart(&args[1..]),
        "scheduler" => cmd_scheduler(&args[1..]),
        "diag" => cmd_diag(),
        "shutdown" => {
            let _ =
                ControlClient::new(&pipe).send(&ControlRequest::simple(ControlAction::Shutdown));
            println!("已发送停止指令。");
        }
        other => {
            eprintln!("未知子命令: {other}");
            print_help();
            std::process::exit(2);
        }
    }
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn current_cli_path() -> String {
    let p = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("agent-awake.exe"));
    let clean = std::fs::canonicalize(&p).unwrap_or(p);
    strip_verbatim_prefix(&clean.to_string_lossy())
}

fn companion_app_exe() -> PathBuf {
    let cli = PathBuf::from(current_cli_path());
    cli.with_file_name("agent-awake-app.exe")
}

fn cmd_hooks(args: &[String]) {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    let target = flag_value(args, "--agent").unwrap_or_else(|| "all".to_string());
    let override_path = flag_value(args, "--settings").map(PathBuf::from);
    let cli = current_cli_path();

    let clients: Vec<HookClient> = match target.as_str() {
        "codex" => vec![HookClient::Codex],
        "antigravity" | "agy" => vec![HookClient::Antigravity],
        "all" => vec![HookClient::Codex, HookClient::Antigravity],
        _ => {
            eprintln!("无效的 --agent 参数: {target}（可选：codex | antigravity | all）");
            std::process::exit(2);
        }
    };

    for client in clients {
        let p = override_path.as_deref();
        match sub {
            "status" => {
                let st = hooks::status(&cli, client, p);
                let label = match st {
                    HookInstallState::Installed => "已安装且正常".to_string(),
                    HookInstallState::NeedsRepair(r) => format!("需要修复 ({r})"),
                    HookInstallState::NotInstalled => "未安装".to_string(),
                };
                println!(
                    "[{}] Hooks 状态：{}（配置文件：{}）",
                    client.display_name(),
                    label,
                    p.map(PathBuf::from)
                        .unwrap_or_else(|| client.default_hooks_path())
                        .display()
                );
            }
            "install" | "repair" => match hooks::install(&cli, client, p) {
                Ok(written) => {
                    println!(
                        "[{}] Hooks 已安全安装/合并至 {}",
                        client.display_name(),
                        written.display()
                    );
                    if client == HookClient::Codex {
                        println!("提示：Codex 遵循官方 Hook 信任机制。请在终端启动 Codex CLI（例如 codex.exe）后再输入 /hooks 审核并信任 Agent Awake 的条目（请勿在 Codex Desktop 聊天框直接输入 /hooks）。");
                    }
                }
                Err(err) => {
                    eprintln!("[{}] 安装失败: {err}", client.display_name());
                    std::process::exit(1);
                }
            },
            "uninstall" => match hooks::uninstall(client, p) {
                Ok(written) => {
                    println!(
                        "[{}] 已卸载 Agent Awake Hooks（已保留用户原有配置）：{}",
                        client.display_name(),
                        written.display()
                    );
                }
                Err(err) => {
                    eprintln!("[{}] 卸载失败: {err}", client.display_name());
                    std::process::exit(1);
                }
            },
            _ => {
                eprintln!(
                    "未知 hooks 子命令: {sub}（可选：status | install | repair | uninstall）"
                );
                std::process::exit(2);
            }
        }
    }
}

fn cmd_status(pipe: &str, json_mode: bool) {
    match ControlClient::new(pipe).send(&ControlRequest::simple(ControlAction::Status)) {
        Ok(reply) if reply.ok => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&reply).unwrap_or_default()
                );
            } else if let Some(snap) = reply.status {
                #[cfg(windows)]
                print!(
                    "{}",
                    agent_awake::win_ui::format_status_text(&snap).replace("\r\n", "\n")
                );
                #[cfg(not(windows))]
                println!(
                    "{}",
                    serde_json::to_string_pretty(&snap).unwrap_or_default()
                );
            }
        }
        Ok(reply) => {
            eprintln!("查询失败: {}", reply.error.unwrap_or_default());
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("无法连接守护进程: {err}");
            std::process::exit(1);
        }
    }
}

fn cmd_pause(args: &[String], pipe: &str) {
    let flag = match args.first().map(String::as_str) {
        Some("on" | "true" | "1") => true,
        Some("off" | "false" | "0") => false,
        _ => {
            eprintln!("用法: agent-awake pause on|off");
            std::process::exit(2);
        }
    };
    let req = ControlRequest {
        flag: Some(flag),
        ..ControlRequest::simple(ControlAction::SetPauseGuard)
    };
    send_and_print(pipe, &req);
}

fn cmd_hold(args: &[String], pipe: &str) {
    let first = args.first().map(String::as_str).unwrap_or("1h");
    let seconds = if first == "off" || first == "cancel" {
        None
    } else if first == "forever" {
        Some(0.0)
    } else if let Some(h_str) = first.strip_suffix('h').or_else(|| first.strip_suffix('H')) {
        match h_str.parse::<u32>() {
            Ok(h) if (1..=24).contains(&h) => Some(f64::from(h) * 3600.0),
            _ => {
                eprintln!("小时数必须是 1–24 之间的整数，例如: agent-awake hold 3h");
                std::process::exit(2);
            }
        }
    } else if let Ok(mins) = first.parse::<f64>() {
        Some((mins * 60.0).max(60.0))
    } else {
        eprintln!("用法: agent-awake hold <1-24>h | <分钟数> | off");
        std::process::exit(2);
    };
    let req = ControlRequest {
        seconds,
        ..ControlRequest::simple(ControlAction::SetManualHold)
    };
    send_and_print(pipe, &req);
}

fn cmd_resume(args: &[String], pipe: &str, json_mode: bool) {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    match sub {
        "list" => cmd_status(pipe, json_mode),
        "add" => cmd_resume_add(&args[1..], pipe),
        "cancel" => {
            if let Some(id) = flag_value(args, "--id") {
                let req = ControlRequest {
                    id: Some(id),
                    ..ControlRequest::simple(ControlAction::CancelSingleResume)
                };
                send_and_print(pipe, &req);
            } else {
                send_and_print(
                    pipe,
                    &ControlRequest::simple(ControlAction::CancelPendingResumes),
                );
            }
        }
        "locate" => {
            let Some(id) = flag_value(args, "--id") else {
                eprintln!("用法: agent-awake resume locate --id <TASK_OR_SESSION_ID>");
                std::process::exit(2);
            };
            let req = ControlRequest {
                id: Some(id),
                ..ControlRequest::simple(ControlAction::LocateTargetSession)
            };
            send_and_print(pipe, &req);
        }
        "bind" => {
            let Some(id) = flag_value(args, "--id") else {
                eprintln!("用法: agent-awake resume bind --id <TASK_OR_SESSION_ID> [--yes]");
                std::process::exit(2);
            };
            if !args.iter().any(|a| a == "--yes" || a == "-y") {
                let inspect = ControlRequest {
                    id: Some(id.clone()),
                    ..ControlRequest::simple(ControlAction::InspectCurrentSession)
                };
                send_and_print(pipe, &inspect);
                println!("请核对以上当前打开的会话信息；确认无误后附加 --yes 执行绑定：agent-awake resume bind --id {id} --yes");
                return;
            }
            let req = ControlRequest {
                id: Some(id),
                ..ControlRequest::simple(ControlAction::BindCurrentSession)
            };
            send_and_print(pipe, &req);
        }
        "retry" => {
            let req = ControlRequest {
                id: flag_value(args, "--id"),
                ..ControlRequest::simple(ControlAction::RetryResumeNow)
            };
            send_and_print(pipe, &req);
        }
        "enable" | "disable" => {
            let req = ControlRequest {
                flag: Some(sub == "enable"),
                ..ControlRequest::simple(ControlAction::SetAutoResume)
            };
            send_and_print(pipe, &req);
        }
        "mode" => {
            let mode = match args.get(1).map(String::as_str) {
                Some("energy" | "a" | "A") => QuotaWaitMode::EnergySaving,
                Some("reliable" | "keep" | "b" | "B") => QuotaWaitMode::ReliableResume,
                _ => {
                    eprintln!("用法: agent-awake resume mode energy|reliable");
                    std::process::exit(2);
                }
            };
            let req = ControlRequest {
                quota_wait_mode: Some(mode),
                ..ControlRequest::simple(ControlAction::SetQuotaWaitMode)
            };
            send_and_print(pipe, &req);
        }
        _ => {
            eprintln!("用法: agent-awake resume list|add --at <时间>|--in <时长>|cancel [--id ID]|locate --id ID|bind --id ID [--yes]|retry [--id ID]|enable|disable|mode energy|reliable");
            std::process::exit(2);
        }
    }
}

fn cmd_resume_add(args: &[String], pipe: &str) {
    let client_str = flag_value(args, "--client").unwrap_or_else(|| "codex".to_string());
    let client = match client_str.to_ascii_lowercase().as_str() {
        "codex" => ResumeClientKind::Codex,
        "antigravity" | "agy" => ResumeClientKind::AntigravityDesktop,
        other => {
            eprintln!("无效的 --client 参数: {other}（可选：codex | antigravity）");
            std::process::exit(2);
        }
    };

    let Some(time_raw) = flag_value(args, "--at").or_else(|| flag_value(args, "--in")) else {
        eprintln!(
            "用法: agent-awake resume add [--client codex|antigravity] (--at \"YYYY-MM-DD HH:MM\" | --at \"HH:MM\" | --in 30m) [--title \"会话标题\"] [--project \"项目名\"] [--from-current]"
        );
        std::process::exit(2);
    };

    let scheduled_at = match parse_user_schedule_time(&time_raw, now()) {
        Ok(ts) => ts,
        Err(err) => {
            eprintln!("时间参数无效: {err}");
            std::process::exit(2);
        }
    };

    let from_current = args.iter().any(|a| a == "--from-current");
    let mut session_title = flag_value(args, "--title").unwrap_or_default();
    let mut project_name = flag_value(args, "--project");
    let mut message_fingerprints = Vec::new();
    let mut window_title = None;
    let mut app_path = None;

    if from_current || session_title.trim().is_empty() {
        use agent_awake::uia::{adapter_for, AppIdentityVerdict, UiaBackend, WindowsUiaBackend};
        let backend = WindowsUiaBackend;
        let adapter = adapter_for(client);
        let wins = match backend.inspect_app_windows(client) {
            Ok(w) => w,
            Err(err) => {
                eprintln!("读取当前打开窗口失败: {err}（请附加 --title 手动指定会话标题）");
                std::process::exit(1);
            }
        };
        let Some(win) = wins.iter().find(|w| {
            matches!(
                adapter.identify_application(w),
                AppIdentityVerdict::Confirmed { .. }
            ) && w.accessibility_tree_exposed
        }) else {
            eprintln!(
                "未检测到可读的 {} 窗口，请先打开对应对话或使用 --title \"会话标题\" 手动指定。",
                adapter.app_name()
            );
            std::process::exit(1);
        };
        let cap = adapter.capture_active_session(win);
        if session_title.trim().is_empty() {
            if let Some(t) = cap.current_session_title {
                session_title = t;
            }
        }
        if project_name.is_none() {
            project_name = cap.project_hint;
        }
        message_fingerprints = cap.message_fingerprints;
        window_title = Some(cap.window_title);
        app_path = Some(cap.executable_path);
    }

    if session_title.trim().is_empty() {
        eprintln!("未能获取目标会话标题，请使用 --title \"会话标题\" 明确指定。");
        std::process::exit(2);
    }

    let draft = ManualResumeDraft {
        client,
        scheduled_at,
        session_title: session_title.trim().to_string(),
        project_name,
        cwd: None,
        session_id: None,
        message_fingerprints,
        window_title,
        app_path,
        manual_binding_confirmed: true,
    };
    let req = ControlRequest {
        manual_resume: Some(draft),
        ..ControlRequest::simple(ControlAction::CreateManualResume)
    };
    send_and_print(pipe, &req);
}

fn cmd_uia_audit(args: &[String], pipe: &str, json_mode: bool) {
    let force_local = args.iter().any(|a| a == "--local");
    if !force_local && !json_mode {
        if let Ok(reply) =
            ControlClient::new(pipe).send(&ControlRequest::simple(ControlAction::UiaAudit))
        {
            if reply.ok {
                let report_path = agent_awake::config::log_dir().join("uia-audit-report.txt");
                if let Ok(text) = std::fs::read_to_string(&report_path) {
                    print!("{text}");
                }
                if let Some(msg) = reply.message {
                    println!("{msg}");
                }
                return;
            }
        }
    }
    let backend = agent_awake::uia::WindowsUiaBackend;
    match agent_awake::uia::write_uia_audit_report(&backend) {
        Ok((report, path)) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_default()
                );
            } else {
                print!("{}", agent_awake::uia::format_uia_audit_report(&report));
                println!("报告已保存至: {}", path.display());
            }
        }
        Err(err) => {
            eprintln!("UIA 审计失败: {err}");
            std::process::exit(1);
        }
    }
}

fn cmd_logs(args: &[String], pipe: &str) {
    let sub = args.first().map(String::as_str).unwrap_or("path");
    match sub {
        "path" => {
            println!("{}", agent_awake::config::log_file_path().display());
        }
        "clear" => {
            if !args.iter().any(|a| a == "--yes" || a == "-y") {
                eprintln!("清除日志需要明确确认，请附加 --yes 参数：agent-awake logs clear --yes");
                std::process::exit(2);
            }
            let client = ControlClient::new(pipe);
            if let Ok(reply) = client.send(&ControlRequest::simple(ControlAction::ClearLogs)) {
                if reply.ok {
                    println!(
                        "{}",
                        reply
                            .message
                            .unwrap_or_else(|| "历史日志已清除。".to_string())
                    );
                    return;
                }
            }
            match agent_awake::config::clear_all_logs() {
                Ok(n) => println!("已清除 {n} 个日志文件（配置与任务状态均已保留）。"),
                Err(e) => {
                    eprintln!("清除日志失败: {e}");
                    std::process::exit(1);
                }
            }
        }
        _ => {
            eprintln!("用法: agent-awake logs path | clear --yes");
            std::process::exit(2);
        }
    }
}

fn cmd_resume_tick(args: &[String], pipe: &str) {
    let id = flag_value(args, "--id");
    let req = ControlRequest {
        id,
        ..ControlRequest::simple(ControlAction::TriggerResumeTick)
    };
    // 如果唤醒时守护进程尚未运行，尝试后台拉起后再发送触发信号
    let client = ControlClient::new(pipe);
    if let Err(AppError::Unreachable(_)) = client.send(&req) {
        let app = companion_app_exe();
        if app.is_file() {
            let mut cmd = std::process::Command::new(&app);
            cmd.arg("--background");
            system::detach_command(&mut cmd);
            let _ = cmd.spawn();
            for _ in 0..30 {
                std::thread::sleep(std::time::Duration::from_millis(200));
                if client.send(&req).is_ok() {
                    return;
                }
            }
        }
    }
}

fn cmd_autostart(args: &[String]) {
    #[cfg(windows)]
    {
        use agent_awake::win_ui::autostart;
        let sub = args.first().map(String::as_str).unwrap_or("status");
        match sub {
            "status" => {
                println!(
                    "开机自启动状态：{}",
                    if autostart::is_enabled() {
                        "已启用"
                    } else {
                        "未启用"
                    }
                );
            }
            "enable" => {
                let app = companion_app_exe();
                if let Err(e) = autostart::set_enabled(true, &app) {
                    eprintln!("启用开机自启动失败: {e}");
                    std::process::exit(1);
                }
                println!("已启用开机自启动: {}", app.display());
            }
            "disable" => {
                let app = companion_app_exe();
                if let Err(e) = autostart::set_enabled(false, &app) {
                    eprintln!("关闭开机自启动失败: {e}");
                    std::process::exit(1);
                }
                println!("已关闭开机自启动。");
            }
            _ => {
                eprintln!("用法: agent-awake autostart status|enable|disable");
                std::process::exit(2);
            }
        }
    }
}

fn cmd_scheduler(args: &[String]) {
    let sched = WindowsTaskScheduler;
    let sub = args.first().map(String::as_str).unwrap_or("list");
    match sub {
        "list" => match sched.list_owned_tasks() {
            Ok(list) if list.is_empty() => {
                println!("当前没有由 Agent Awake 创建的定时唤醒计划任务。")
            }
            Ok(list) => {
                for t in list {
                    println!(" - {t}");
                }
            }
            Err(e) => {
                eprintln!("查询计划任务失败: {e}");
                std::process::exit(1);
            }
        },
        "clear" => match sched.delete_all_owned_tasks() {
            Ok(n) => println!("已清理 {n} 个 Agent Awake 定时唤醒计划任务。"),
            Err(e) => {
                eprintln!("清理计划任务失败: {e}");
                std::process::exit(1);
            }
        },
        _ => {
            eprintln!("用法: agent-awake scheduler list|clear");
            std::process::exit(2);
        }
    }
}

fn cmd_diag() {
    println!("Agent Awake v{VERSION} 环境诊断报告（Desktop UIA 模式）");
    println!("==============================================");
    let cli = current_cli_path();
    println!(
        "Codex Hooks 状态：{:?}",
        hooks::status(&cli, HookClient::Codex, None)
    );
    println!(
        "Antigravity Hooks 状态：{:?}",
        hooks::status(&cli, HookClient::Antigravity, None)
    );
    println!("\n--- Windows UIA 控件树快速审计 ---");
    let report = agent_awake::uia::run_full_uia_audit(&agent_awake::uia::WindowsUiaBackend);
    print!("{}", agent_awake::uia::format_uia_audit_report(&report));
    println!("\n{}", system::run_power_diagnostics());
}

fn send_and_print(pipe: &str, req: &ControlRequest) {
    match ControlClient::new(pipe).send(req) {
        Ok(reply) if reply.ok => {
            println!(
                "{}",
                reply.message.unwrap_or_else(|| "操作成功。".to_string())
            );
        }
        Ok(reply) => {
            eprintln!("操作失败: {}", reply.error.unwrap_or_default());
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("无法连接守护进程: {err}");
            std::process::exit(1);
        }
    }
}

fn print_help() {
    println!(
        "Agent Awake v{VERSION} — AI Agent 智能防睡眠与 Windows UIA 自动续跑工具

用法：
  agent-awake status [--json] [--pipe PATH]
  agent-awake hooks status|install|repair|uninstall [--agent codex|antigravity|all] [--settings PATH]
  agent-awake hook --agent codex|antigravity [--pipe PATH]
  agent-awake mcp [--pipe PATH]
  agent-awake pause on|off [--pipe PATH]
  agent-awake hold <1-24>h|<分钟数>|off [--pipe PATH]
  agent-awake resume list|add --at <时间>|--in <时长> [--client codex|antigravity] [--title 标题] [--project 项目] [--from-current]|cancel [--id ID]|locate --id ID|bind --id ID [--yes]|retry [--id ID]|enable|disable|mode energy|reliable [--pipe PATH]
  agent-awake resume-tick [--id ID] [--pipe PATH]
  agent-awake uia-audit [--json] [--local] [--pipe PATH]
  agent-awake logs path|clear --yes [--pipe PATH]
  agent-awake autostart status|enable|disable
  agent-awake scheduler list|clear
  agent-awake diag
  agent-awake shutdown [--pipe PATH]"
    );
}
