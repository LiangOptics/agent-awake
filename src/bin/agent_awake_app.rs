//! `agent-awake-app.exe` 后台守护进程与纯原生 Win32 系统托盘主程序。
//! 支持：
//! - 正常托盘运行（默认或 `--background` 静默托盘启动）
//! - `--headless` 无界面守护模式
//! - `--serve <PIPE_PATH>` 完全隔离测试模式（使用 FakePower / FakeScheduler / FakeResumeExecutor，不触碰真实系统电源与计划任务）

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use agent_awake::antigravity_monitor::AntigravityMonitor;
use agent_awake::codex_monitor::CodexRolloutMonitor;
use agent_awake::config::{clear_all_logs, init_logger, log_error, log_info, log_warn, AppConfig};
use agent_awake::hooks::{self, HookClient, HookInstallState};
use agent_awake::ipc::{default_pipe_path, ControlServer};
use agent_awake::models::*;
use agent_awake::power::{self, FakePower, WakeEventTracker};
use agent_awake::registry::TaskRegistry;
use agent_awake::resume::{AlwaysReadyQuotaChecker, ResumeManager, ResumeNotification};
use agent_awake::scheduler::FakeScheduler;
use agent_awake::uia::{write_uia_audit_report, MockUiaBackend};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

#[cfg(windows)]
use agent_awake::win_ui::{self, ToastLevel, ToastMessage, UiAction};

struct DaemonState {
    registry: TaskRegistry,
    resume_mgr: ResumeManager,
    ephemeral: bool,
    cli_exe: PathBuf,
    app_exe: PathBuf,
    snap_cache: Arc<RwLock<StatusSnapshot>>,
    #[cfg(windows)]
    toast_tx: Option<std::sync::mpsc::Sender<ToastMessage>>,
}

impl DaemonState {
    fn emit_toast(&self, title: String, body: String, is_error: bool, is_warn: bool) {
        if !self.registry.config.notifications_enabled {
            return;
        }
        #[cfg(windows)]
        if let Some(tx) = &self.toast_tx {
            let level = if is_error {
                ToastLevel::Error
            } else if is_warn {
                ToastLevel::Warn
            } else {
                ToastLevel::Info
            };
            let _ = tx.send(ToastMessage { title, body, level });
        }
        #[cfg(not(windows))]
        let _ = (title, body, is_error, is_warn);
    }

    fn emit_resume_notifications(&self, notes: Vec<ResumeNotification>) {
        for n in notes {
            self.emit_toast(n.title, n.body, n.is_error, !n.is_error);
        }
    }

    fn refresh_hooks_status(&mut self) {
        let cli = strip_verbatim_prefix(&self.cli_exe.to_string_lossy());
        self.registry.codex_hooks_installed =
            hooks::status(&cli, HookClient::Codex, None) == HookInstallState::Installed;
        self.registry.antigravity_hooks_installed =
            hooks::status(&cli, HookClient::Antigravity, None) == HookInstallState::Installed;
    }

    fn drain_and_enqueue_quota_events(&mut self) {
        let events = self.registry.drain_quota_events();
        let now_ts = self.registry.current_time();
        for ev in events {
            if let Some(note) =
                self.resume_mgr
                    .enqueue_quota_event(ev, &self.registry.config, now_ts)
            {
                self.emit_resume_notifications(vec![note]);
            }
        }
        self.registry.reconcile_power(self.resume_mgr.records());
    }

    fn tick_all(&mut self) {
        self.drain_and_enqueue_quota_events();
        self.publish_snapshot();
        let now_ts = self.registry.current_time();
        let cfg = self.registry.config.clone();
        let notes = self
            .resume_mgr
            .process_due(now_ts, &cfg, &mut self.registry);
        self.emit_resume_notifications(notes);
        self.registry.tick(self.resume_mgr.records());
        if self.registry.take_config_dirty() {
            self.save_config();
            let updated_cfg = self.registry.config.clone();
            self.resume_mgr
                .sync_schedules_for_mode(&updated_cfg, now_ts);
        }
        self.publish_snapshot();
    }

    fn save_config(&self) {
        if !self.ephemeral {
            let _ = self.registry.config.save();
        }
    }

    fn snapshot(&self) -> StatusSnapshot {
        self.registry.snapshot(self.resume_mgr.records())
    }

    /// 将最新只读状态写入无阻塞快照缓存，保证 Win32 UI 线程绝不因后台 UIA/IO 持锁而无响应。
    fn publish_snapshot(&self) {
        let snap = self.snapshot();
        if let Ok(mut w) = self.snap_cache.write() {
            *w = snap;
        }
    }

    fn handle_request(&mut self, req: ControlRequest, shutdown_flag: &AtomicBool) -> ControlReply {
        let now_ts = self.registry.current_time();
        match req.action {
            ControlAction::Status => ControlReply::ok(self.snapshot()),
            ControlAction::ReportEvent => {
                let Some(ev) = req.event else {
                    return ControlReply::fail("缺少事件载荷");
                };
                let tid = self.registry.ingest_event(ev, self.resume_mgr.records());
                self.drain_and_enqueue_quota_events();
                let mut reply = ControlReply::ok(self.snapshot());
                reply.task_id = (!tid.is_empty()).then_some(tid);
                reply
            }
            ControlAction::McpAcquire => {
                let title = req.title.unwrap_or_else(|| "MCP 保活任务".to_string());
                let ttl = req.seconds.unwrap_or(300.0);
                match self.registry.mcp_acquire(
                    &title,
                    ttl,
                    req.process_id,
                    self.resume_mgr.records(),
                ) {
                    Ok(tid) => {
                        let mut reply = ControlReply::ok(self.snapshot());
                        reply.task_id = Some(tid);
                        reply
                    }
                    Err(e) => ControlReply::fail(e.to_string()),
                }
            }
            ControlAction::McpHeartbeat => {
                let Some(tid) = req.id else {
                    return ControlReply::fail("缺少租约 id");
                };
                match self.registry.mcp_heartbeat(
                    &tid,
                    req.seconds.unwrap_or(300.0),
                    req.detail,
                    self.resume_mgr.records(),
                ) {
                    Ok(()) => ControlReply::ok(self.snapshot()),
                    Err(e) => ControlReply::fail(e.to_string()),
                }
            }
            ControlAction::McpRelease => {
                if let Some(tid) = req.id {
                    self.registry.mcp_release(&tid, self.resume_mgr.records());
                }
                ControlReply::ok(self.snapshot())
            }
            ControlAction::SetPauseGuard => {
                let paused = req.flag.unwrap_or(!self.registry.power_paused);
                self.registry
                    .set_power_paused_with_pending(paused, self.resume_mgr.records());
                let mut reply = ControlReply::ok(self.snapshot());
                reply.message = Some(if paused {
                    "已暂停防睡眠保护。".to_string()
                } else {
                    "已恢复防睡眠保护。".to_string()
                });
                reply
            }
            ControlAction::SetManualHold => {
                let res = self
                    .registry
                    .set_manual_hold_with_pending(req.seconds, self.resume_mgr.records());
                match res {
                    Ok(()) => {
                        if self.registry.take_config_dirty() {
                            self.save_config();
                        }
                        let mut reply = ControlReply::ok(self.snapshot());
                        reply.message = Some(if req.seconds.is_some() {
                            "已开启临时保持唤醒（仅阻止系统睡眠，允许息屏）。".to_string()
                        } else {
                            "已取消临时保持唤醒并恢复原睡眠策略。".to_string()
                        });
                        reply
                    }
                    Err(err) => {
                        let mut reply = ControlReply::fail(err);
                        reply.status = Some(self.snapshot());
                        reply
                    }
                }
            }
            ControlAction::SetAutoResume => {
                let enabled = req
                    .flag
                    .unwrap_or(!self.registry.config.auto_resume_enabled);
                self.registry.config.auto_resume_enabled = enabled;
                self.save_config();
                self.resume_mgr
                    .sync_schedules_for_mode(&self.registry.config, now_ts);
                self.registry.reconcile_power(self.resume_mgr.records());
                let mut reply = ControlReply::ok(self.snapshot());
                reply.message = Some(if enabled {
                    "已启用 Desktop UIA 自动续跑。".to_string()
                } else {
                    "已关闭 Desktop UIA 自动续跑。".to_string()
                });
                reply
            }
            ControlAction::SetDesktopLockFork | ControlAction::SetCodexExecutionMode => {
                // v0.2.1 统一为 Desktop UIA 自动续跑，不再支持 CLI 无人值守模式或自动 Fork
                let mut reply = ControlReply::ok(self.snapshot());
                reply.message = Some(
                    "当前版本已统一为 Desktop UIA 自动续跑（不使用 CLI，不创建 Fork）。"
                        .to_string(),
                );
                reply
            }
            ControlAction::SetQuotaWaitMode => {
                if let Some(mode) = req.quota_wait_mode {
                    match self
                        .registry
                        .set_sleep_policy(mode, self.resume_mgr.records())
                    {
                        Ok(()) => {
                            if self.registry.take_config_dirty() {
                                self.save_config();
                            }
                            self.resume_mgr
                                .sync_schedules_for_mode(&self.registry.config, now_ts);
                        }
                        Err(err) => {
                            let mut reply = ControlReply::fail(format!(
                                "切换睡眠策略失败（已保留原有策略）：{err}"
                            ));
                            reply.status = Some(self.snapshot());
                            return reply;
                        }
                    }
                }
                let mut reply = ControlReply::ok(self.snapshot());
                reply.message = Some(format!(
                    "已切换睡眠策略为：{}",
                    self.registry.config.quota_wait_mode.label_zh()
                ));
                reply
            }
            ControlAction::ClearLogs => match clear_all_logs() {
                Ok(n) => {
                    let mut reply = ControlReply::ok(self.snapshot());
                    reply.message = Some(format!(
                        "已清除 {n} 个日志文件（任务状态、用户配置、会话标识、自动续跑计划与睡眠策略均已保留）。"
                    ));
                    reply
                }
                Err(err) => ControlReply::fail(format!("清除日志失败: {err}")),
            },
            ControlAction::UiaAudit => {
                let backend = self.resume_mgr.uia_backend();
                match write_uia_audit_report(backend.as_ref()) {
                    Ok((_, path)) => {
                        let mut reply = ControlReply::ok(self.snapshot());
                        reply.message = Some(format!("UIA 审计报告已生成：{}", path.display()));
                        reply
                    }
                    Err(err) => ControlReply::fail(err),
                }
            }
            ControlAction::CancelPendingResumes => {
                let n = self.resume_mgr.cancel_all();
                self.registry.reconcile_power(self.resume_mgr.records());
                let mut reply = ControlReply::ok(self.snapshot());
                reply.message = Some(format!("已取消 {n} 个待恢复任务。"));
                reply
            }
            ControlAction::CancelSingleResume => {
                let Some(tid) = req.id.as_deref() else {
                    return ControlReply::fail("缺少待恢复任务 id");
                };
                if self.resume_mgr.cancel_one(tid) {
                    self.registry.reconcile_power(self.resume_mgr.records());
                    let mut reply = ControlReply::ok(self.snapshot());
                    reply.message = Some(format!("已单独取消待恢复任务 {tid}。"));
                    reply
                } else {
                    ControlReply::fail(format!("未找到可取消的待恢复任务: {tid}"))
                }
            }
            ControlAction::LocateTargetSession => {
                let Some(tid) = req.id.as_deref() else {
                    return ControlReply::fail("缺少待恢复任务 id");
                };
                match self.resume_mgr.locate_target_session(tid, now_ts) {
                    Ok(msg) => {
                        let mut reply = ControlReply::ok(self.snapshot());
                        reply.message = Some(msg);
                        reply
                    }
                    Err(err) => {
                        let mut reply = ControlReply::fail(err);
                        reply.status = Some(self.snapshot());
                        reply
                    }
                }
            }
            ControlAction::InspectCurrentSession => {
                let client = req
                    .id
                    .as_deref()
                    .and_then(|tid| {
                        self.resume_mgr
                            .records()
                            .iter()
                            .find(|r| r.id == tid || r.session_id == tid)
                            .map(|r| r.client)
                    })
                    .unwrap_or(ResumeClientKind::Codex);
                match self.resume_mgr.inspect_current_session(client) {
                    Ok(cap) => {
                        let mut reply = ControlReply::ok(self.snapshot());
                        reply.message =
                            Some(serde_json::to_string_pretty(&cap).unwrap_or_default());
                        reply
                    }
                    Err(err) => ControlReply::fail(err),
                }
            }
            ControlAction::BindCurrentSession => {
                let Some(tid) = req.id.as_deref() else {
                    return ControlReply::fail("缺少待恢复任务 id");
                };
                match self.resume_mgr.bind_current_session(tid, now_ts) {
                    Ok(msg) => {
                        let cfg = self.registry.config.clone();
                        self.resume_mgr.sync_schedules_for_mode(&cfg, now_ts);
                        self.registry.reconcile_power(self.resume_mgr.records());
                        let mut reply = ControlReply::ok(self.snapshot());
                        reply.message = Some(msg);
                        reply
                    }
                    Err(err) => {
                        let mut reply = ControlReply::fail(err);
                        reply.status = Some(self.snapshot());
                        reply
                    }
                }
            }
            ControlAction::CreateManualResume => {
                let Some(draft) = req.manual_resume else {
                    return ControlReply::fail("缺少手动定时恢复任务参数 (manual_resume)");
                };
                let cfg = self.registry.config.clone();
                match self.resume_mgr.create_manual_resume(draft, &cfg, now_ts) {
                    Ok((created, note)) => {
                        self.registry.reconcile_power(self.resume_mgr.records());
                        self.emit_resume_notifications(vec![note.clone()]);
                        let mut reply = ControlReply::ok(self.snapshot());
                        reply.task_id = Some(created.id);
                        reply.message = Some(format!("{}\n{}", note.title, note.body));
                        reply
                    }
                    Err(err) => ControlReply::fail(err),
                }
            }
            ControlAction::RetryResumeNow => {
                let n = self.resume_mgr.request_retry_now(req.id.as_deref(), now_ts);
                let cfg = self.registry.config.clone();
                let notes = self
                    .resume_mgr
                    .process_due(now_ts, &cfg, &mut self.registry);
                self.emit_resume_notifications(notes);
                let mut reply = ControlReply::ok(self.snapshot());
                reply.message = Some(format!("已触发 {n} 个待恢复任务立即重试。"));
                reply
            }
            ControlAction::TriggerResumeTick => {
                log_info(
                    "daemon",
                    &format!("收到唤醒/定时续跑触发 (id={:?})", req.id),
                );
                let cfg = self.registry.config.clone();
                let notes = self
                    .resume_mgr
                    .process_due(now_ts, &cfg, &mut self.registry);
                self.emit_resume_notifications(notes);
                ControlReply::ok(self.snapshot())
            }
            ControlAction::Shutdown => {
                self.registry.shutdown();
                shutdown_flag.store(true, Ordering::SeqCst);
                let mut reply = ControlReply::ok(self.snapshot());
                reply.message = Some("Agent Awake 正在退出。".to_string());
                reply
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("agent-awake-app {VERSION}");
        return;
    }

    let serve_pipe = args
        .iter()
        .position(|a| a == "--serve")
        .and_then(|i| args.get(i + 1).cloned());
    let ephemeral = serve_pipe.is_some();
    let background = args.iter().any(|a| a == "--background");
    let headless = (ephemeral && !args.iter().any(|a| a == "--show-ui"))
        || args.iter().any(|a| a == "--headless");
    #[cfg(windows)]
    let ui_options = {
        let mode = if args.iter().any(|a| a == "--legacy-ui") {
            win_ui::UiMode::Legacy
        } else if args.iter().any(|a| a == "--modern-ui") {
            win_ui::UiMode::Modern
        } else {
            win_ui::UiMode::default()
        };
        let initial_theme = if args.iter().any(|a| a == "--light-theme") {
            win_ui::ThemeKind::Light
        } else {
            win_ui::ThemeKind::Dark
        };
        win_ui::UiLaunchOptions {
            start_minimized: background,
            mode,
            initial_theme,
        }
    };

    let config = if ephemeral {
        AppConfig::default()
    } else {
        AppConfig::load()
    };
    if !ephemeral {
        init_logger(config.log_max_bytes, config.log_keep_files);
    }

    let app_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("agent-awake-app.exe"));
    let app_exe = std::fs::canonicalize(&app_exe)
        .map(|p| PathBuf::from(strip_verbatim_prefix(&p.to_string_lossy())))
        .unwrap_or(app_exe);
    let cli_exe = app_exe.with_file_name("agent-awake.exe");

    let (registry, resume_mgr) = if ephemeral {
        let tmp_store = std::env::temp_dir().join(format!("agent-awake-serve-{}.json", new_id()));
        let mut mgr = ResumeManager::new(
            tmp_store,
            cli_exe.clone(),
            Arc::new(FakeScheduler::default()),
            Arc::new(MockUiaBackend::default()),
            Arc::new(AlwaysReadyQuotaChecker),
        );
        mgr.skip_cwd_exists_check = true;
        mgr.isolate_mutex = true;
        (
            TaskRegistry::new(Box::new(FakePower::default()), config.clone()),
            mgr,
        )
    } else {
        let mut mgr = ResumeManager::default_live(cli_exe.clone());
        let reg = TaskRegistry::new(power::native(), config.clone());
        mgr.sync_schedules_for_mode(&reg.config, now());
        (reg, mgr)
    };

    #[cfg(windows)]
    let (toast_tx, toast_rx) = std::sync::mpsc::channel::<ToastMessage>();

    let initial_snap = registry.snapshot(resume_mgr.records());
    let snap_cache = Arc::new(RwLock::new(initial_snap));

    let mut initial_state = DaemonState {
        registry,
        resume_mgr,
        ephemeral,
        cli_exe,
        app_exe,
        snap_cache: snap_cache.clone(),
        #[cfg(windows)]
        toast_tx: (!headless).then_some(toast_tx),
    };
    if !ephemeral {
        initial_state.refresh_hooks_status();
    }
    initial_state.publish_snapshot();
    let shared = Arc::new(Mutex::new(initial_state));
    let shutdown_flag = Arc::new(AtomicBool::new(false));

    let pipe_path = serve_pipe.unwrap_or_else(default_pipe_path);
    let ipc_shared = shared.clone();
    let ipc_snap_cache = snap_cache.clone();
    let ipc_shutdown = shutdown_flag.clone();
    let server = match ControlServer::start(
        &pipe_path,
        Arc::new(move |req| {
            if matches!(req.action, ControlAction::Status) {
                let snap = ipc_snap_cache
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                return ControlReply::ok(snap);
            }
            let mut st = ipc_shared.lock().unwrap_or_else(|e| e.into_inner());
            let reply = st.handle_request(req, &ipc_shutdown);
            st.publish_snapshot();
            reply
        }),
    ) {
        Ok(s) => s,
        Err(err) => {
            log_warn("daemon", &format!("启动 IPC 失败: {err}"));
            eprintln!("agent-awake-app: {err}");
            std::process::exit(1);
        }
    };

    log_info(
        "daemon",
        &format!("Agent Awake v{VERSION} 已启动 (pipe={pipe_path}, ephemeral={ephemeral})"),
    );

    let wake_tracker = if !ephemeral {
        Some(WakeEventTracker::start())
    } else {
        None
    };

    // 线程 1：每秒刷新任务注册表、检测系统唤醒事件、推进到期自动续跑
    {
        let st_arc = shared.clone();
        let stop_arc = shutdown_flag.clone();
        let wt = wake_tracker.clone();
        std::thread::Builder::new()
            .name("agent-awake-tick".into())
            .spawn(move || {
                let mut last_wake_seq = 0u64;
                let mut hook_check_counter = 0u32;
                while !stop_arc.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_secs(1));
                    let mut st = st_arc.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(tracker) = &wt {
                        let seq = tracker.wake_seq();
                        if seq != last_wake_seq {
                            last_wake_seq = seq;
                            st.registry.last_wake_source = tracker.last_wake_label();
                            log_info(
                                "power",
                                &format!("检测到系统唤醒事件: {:?}", st.registry.last_wake_source),
                            );
                            let wake_ts = st.registry.current_time();
                            let cfg = st.registry.config.clone();
                            st.resume_mgr.on_system_wake(wake_ts, &cfg);
                        }
                    }
                    st.tick_all();
                    hook_check_counter += 1;
                    if hook_check_counter >= 30 && !st.ephemeral {
                        hook_check_counter = 0;
                        st.refresh_hooks_status();
                    }
                }
            })
            .ok();
    }

    // 线程 2：低频增量校核 Codex rollout 日志与 Antigravity 本地官方状态 DB（非测试隔离模式下启用）
    if !ephemeral {
        let st_arc = shared.clone();
        let stop_arc = shutdown_flag.clone();
        let poll_ms = config.monitor_poll_interval_ms.clamp(1000, 10_000);
        std::thread::Builder::new()
            .name("agent-awake-monitors".into())
            .spawn(move || {
                let mut codex_mon = CodexRolloutMonitor::new(CodexRolloutMonitor::default_home());
                let mut agy_mon = AntigravityMonitor::new(AntigravityMonitor::default_gemini_dir());
                while !stop_arc.load(Ordering::SeqCst) {
                    let codex_events = codex_mon.poll();
                    let agy_poll = agy_mon.poll();

                    {
                        let mut guard = st_arc.lock().unwrap_or_else(|e| e.into_inner());
                        let st = &mut *guard;
                        for ev in codex_events {
                            st.registry.ingest_event(ev, st.resume_mgr.records());
                        }
                        if agy_poll.authoritative {
                            let mapped: Vec<_> = agy_poll
                                .active
                                .into_iter()
                                .map(|c| {
                                    (
                                        c.conversation_id,
                                        c.title,
                                        c.cwd,
                                        c.state,
                                        c.language_server_pid,
                                    )
                                })
                                .collect();
                            st.registry
                                .sync_antigravity_official_active(&mapped, st.resume_mgr.records());
                        }
                        st.drain_and_enqueue_quota_events();
                        st.publish_snapshot();
                    }

                    std::thread::sleep(Duration::from_millis(poll_ms));
                }
            })
            .ok();
    }

    if headless {
        while !shutdown_flag.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
        }
        shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .registry
            .shutdown();
        server.stop();
        return;
    }

    #[cfg(windows)]
    {
        let (action_tx, action_rx) = std::sync::mpsc::channel::<UiAction>();
        let act_shared = shared.clone();
        let act_stop = shutdown_flag.clone();
        std::thread::Builder::new()
            .name("agent-awake-ui-actions".into())
            .spawn(move || {
                while let Ok(action) = action_rx.recv() {
                    let mut guard = act_shared.lock().unwrap_or_else(|e| e.into_inner());
                    let st = &mut *guard;
                    let now_ts = st.registry.current_time();
                    match action {
                        UiAction::TogglePauseGuard => {
                            let next = !st.registry.power_paused;
                            st.registry
                                .set_power_paused_with_pending(next, st.resume_mgr.records());
                        }
                        UiAction::SetManualHold(secs) => {
                            if let Err(err) = st
                                .registry
                                .set_manual_hold_with_pending(secs, st.resume_mgr.records())
                            {
                                st.emit_toast(
                                    "临时保持唤醒失败".to_string(),
                                    err,
                                    true,
                                    false,
                                );
                            } else if st.registry.take_config_dirty() {
                                st.save_config();
                            }
                        }
                        UiAction::SetTempHoldHours(hours) => {
                            match st
                                .registry
                                .set_temp_hold_hours(hours, st.resume_mgr.records())
                            {
                                Ok(until) => {
                                    if st.registry.take_config_dirty() {
                                        st.save_config();
                                    }
                                    st.emit_toast(
                                        "临时保持唤醒已开启".to_string(),
                                        format!(
                                            "将保持系统唤醒 {hours} 小时（预计 {} 结束，允许息屏）。",
                                            format_local_time(until)
                                        ),
                                        false,
                                        false,
                                    );
                                }
                                Err(err) => {
                                    st.emit_toast(
                                        "临时保持唤醒失败".to_string(),
                                        err,
                                        true,
                                        false,
                                    );
                                }
                            }
                        }
                        UiAction::ToggleAutoResume => {
                            st.registry.config.auto_resume_enabled =
                                !st.registry.config.auto_resume_enabled;
                            st.save_config();
                            let cfg = st.registry.config.clone();
                            st.resume_mgr.sync_schedules_for_mode(&cfg, now_ts);
                            st.registry.reconcile_power(st.resume_mgr.records());
                        }
                        UiAction::CancelPendingResumes => {
                            st.resume_mgr.cancel_all();
                            st.registry.reconcile_power(st.resume_mgr.records());
                        }
                        UiAction::CancelSingleResume(id) => {
                            if st.resume_mgr.cancel_one(&id) {
                                st.registry.reconcile_power(st.resume_mgr.records());
                                st.emit_toast(
                                    "已取消单个待恢复任务".to_string(),
                                    "其余待恢复任务保持不变。".to_string(),
                                    false,
                                    false,
                                );
                            }
                        }
                        UiAction::RetryResumeNow => {
                            st.resume_mgr.request_retry_now(None, now_ts);
                            let cfg = st.registry.config.clone();
                            let notes = st.resume_mgr.process_due(
                                now_ts,
                                &cfg,
                                &mut st.registry,
                            );
                            st.emit_resume_notifications(notes);
                        }
                        UiAction::RetrySingleResume(id) => {
                            st.resume_mgr.request_retry_now(Some(&id), now_ts);
                            let cfg = st.registry.config.clone();
                            let notes = st.resume_mgr.process_due(
                                now_ts,
                                &cfg,
                                &mut st.registry,
                            );
                            st.emit_resume_notifications(notes);
                        }
                        UiAction::LocateTargetSession(id) => {
                            match st.resume_mgr.locate_target_session(&id, now_ts) {
                                Ok(msg) => {
                                    st.emit_toast(
                                        "已定位目标会话（未发送内容）".to_string(),
                                        msg,
                                        false,
                                        false,
                                    );
                                }
                                Err(err) => {
                                    st.emit_toast(
                                        "定位目标会话失败".to_string(),
                                        err,
                                        true,
                                        false,
                                    );
                                }
                            }
                        }
                        UiAction::BindCurrentSession(id) => {
                            match st.resume_mgr.bind_current_session(&id, now_ts) {
                                Ok(msg) => {
                                    let cfg = st.registry.config.clone();
                                    st.resume_mgr.sync_schedules_for_mode(&cfg, now_ts);
                                    st.registry.reconcile_power(st.resume_mgr.records());
                                    st.emit_toast(
                                        "已手动绑定当前会话".to_string(),
                                        msg,
                                        false,
                                        false,
                                    );
                                }
                                Err(err) => {
                                    st.emit_toast(
                                        "绑定当前会话失败".to_string(),
                                        err,
                                        true,
                                        false,
                                    );
                                }
                            }
                        }
                        UiAction::CreateManualResume(draft) => {
                            let cfg = st.registry.config.clone();
                            match st.resume_mgr.create_manual_resume(draft, &cfg, now_ts) {
                                Ok((_, note)) => {
                                    st.registry.reconcile_power(st.resume_mgr.records());
                                    st.emit_resume_notifications(vec![note]);
                                }
                                Err(err) => {
                                    st.emit_toast(
                                        "新建定时唤醒与恢复任务失败".to_string(),
                                        err,
                                        true,
                                        false,
                                    );
                                }
                            }
                        }
                        UiAction::SetQuotaWaitMode(mode) => {
                            match st
                                .registry
                                .set_sleep_policy(mode, st.resume_mgr.records())
                            {
                                Ok(()) => {
                                    if st.registry.take_config_dirty() {
                                        st.save_config();
                                    }
                                    let cfg = st.registry.config.clone();
                                    st.resume_mgr.sync_schedules_for_mode(&cfg, now_ts);
                                }
                                Err(err) => {
                                    st.emit_toast(
                                        "Windows 电源请求失败".to_string(),
                                        format!("切换睡眠策略失败（已保留原有策略）：{err}"),
                                        true,
                                        false,
                                    );
                                }
                            }
                        }
                        UiAction::ToggleAutostart => {
                            let next = !win_ui::autostart::is_enabled();
                            if let Err(e) = win_ui::autostart::set_enabled(next, &st.app_exe) {
                                st.registry.last_error = Some(format!("修改开机自启动失败: {e}"));
                            }
                        }
                        UiAction::OpenLogFile => {}
                        UiAction::ClearLogs => match clear_all_logs() {
                            Ok(n) => {
                                st.emit_toast(
                                    "历史日志已清除".to_string(),
                                    format!("已清理 {n} 个日志文件，任务状态、配置与策略均已保留。"),
                                    false,
                                    false,
                                );
                            }
                            Err(err) => {
                                log_error("log", &format!("清除日志失败: {err}"));
                                st.emit_toast(
                                    "清除日志失败".to_string(),
                                    err.to_string(),
                                    true,
                                    false,
                                );
                            }
                        },
                        UiAction::PowerResumed => {
                            let cfg = st.registry.config.clone();
                            st.resume_mgr.on_system_wake(now_ts, &cfg);
                            let notes = st.resume_mgr.process_due(
                                now_ts,
                                &cfg,
                                &mut st.registry,
                            );
                            st.emit_resume_notifications(notes);
                        }
                        UiAction::Exit => {
                            st.registry.shutdown();
                            st.publish_snapshot();
                            act_stop.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                    st.publish_snapshot();
                }
            })
            .ok();

        // UI 线程只从独立 RwLock 快照缓存读取状态，绝不争抢 DaemonState 互斥锁，彻底消除无响应挂起 (Event 1002)
        let ui_snap_cache = snap_cache.clone();
        let snap_provider = Arc::new(move || {
            ui_snap_cache
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        });
        win_ui::run_tray_loop_with_options(
            snap_provider,
            action_tx,
            toast_rx,
            shutdown_flag.clone(),
            ui_options,
        );
        shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .registry
            .shutdown();
        server.stop();
    }
}
