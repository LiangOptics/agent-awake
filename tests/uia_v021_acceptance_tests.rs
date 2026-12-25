//! Agent Awake v0.2.1 全面验收测试套件：
//! - UIA 测试（1–10 项：Codex/Antigravity 树审计、目标匹配、Continue 按钮、空/非空输入框、生成中识别、锁屏等待、多会话防误发、UIA 失败不盲输、防重复发送）
//! - 睡眠策略同步测试（1–7 项：立即生效、主界面/右上角/托盘同步、撤销释放、任务防睡眠互不干扰、Win32 API 失败回滚）
//! - 自定义临时保持唤醒测试（1–6 项：1–24 校验、倒计时与预计结束时间、重启保持剩余时间与到期恢复、提前取消、与任务防睡眠完全独立）
//! - 日志清除测试（1–5 项：清理主日志与轮转日志、保留配置、保留任务状态、清除后继续正常写入）

use agent_awake::app_state::{
    format_temp_hold_remaining, format_tooltip, overall_status_badge, UiEventTracker,
};
use agent_awake::config::{clear_logs_in_dir, AppConfig};
use agent_awake::models::*;
use agent_awake::power::FakePower;
use agent_awake::registry::TaskRegistry;
use agent_awake::resume::{AlwaysReadyQuotaChecker, ResumeManager};
use agent_awake::scheduler::FakeScheduler;
use agent_awake::uia::{
    run_full_uia_audit, MockUiaAction, MockUiaBackend, SessionLockState, UiaControlType,
    UiaNodeInfo, UiaWindowSnapshot, DEFAULT_UIA_CONTINUE_TEXT,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn node(
    id: &str,
    depth: usize,
    ct: UiaControlType,
    name: &str,
    value: Option<&str>,
    enabled: bool,
) -> UiaNodeInfo {
    UiaNodeInfo {
        node_id: id.to_string(),
        depth,
        control_type: ct,
        name: name.to_string(),
        automation_id: String::new(),
        class_name: String::new(),
        aria_role: match ct {
            UiaControlType::Edit => "textbox",
            UiaControlType::Button => "button",
            UiaControlType::Document => "document",
            _ => "",
        }
        .to_string(),
        value: value.map(String::from),
        bounds: Default::default(),
        is_enabled: enabled,
        is_offscreen: false,
        has_invoke: ct == UiaControlType::Button,
        has_value: ct == UiaControlType::Edit,
        value_read_only: ct != UiaControlType::Edit,
        has_text: matches!(ct, UiaControlType::Edit | UiaControlType::Document),
        has_legacy: true,
        has_selection_item: false,
        is_selected: false,
        has_expand_collapse: false,
        is_expanded: None,
        has_scroll_item: false,
    }
}

fn codex_win(
    hwnd: isize,
    session_title: &str,
    keyword: &str,
    continue_btn: Option<&str>,
    stop_btn: Option<&str>,
    input_val: Option<&str>,
    exposed: bool,
) -> UiaWindowSnapshot {
    let mut nodes = vec![
        node("0.1", 2, UiaControlType::Document, "Codex", None, true),
        node("0.2", 3, UiaControlType::Text, session_title, None, true),
        node("0.3", 3, UiaControlType::Text, keyword, None, true),
        node(
            "0.4",
            3,
            UiaControlType::Edit,
            "和 Codex 一起工作",
            input_val,
            true,
        ),
    ];
    if let Some(btn) = continue_btn {
        nodes.push(node("0.5", 3, UiaControlType::Button, btn, None, true));
    }
    if let Some(stop) = stop_btn {
        nodes.push(node("0.6", 3, UiaControlType::Button, stop, None, true));
    }
    UiaWindowSnapshot {
        hwnd,
        process_id: 17984,
        process_creation_time: Some("133000000000000000".into()),
        process_name: "ChatGPT.exe".to_string(),
        executable_path:
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1120.6357.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe"
                .to_string(),
        package_family_name: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
        window_title: "ChatGPT".to_string(),
        class_name: "Chrome_WidgetWin_1".to_string(),
        bounds: Default::default(),
        is_minimized: false,
        accessibility_tree_exposed: exposed,
        nodes,
    }
}

fn agy_win(
    hwnd: isize,
    session_title: &str,
    keyword: &str,
    continue_btn: Option<&str>,
    stop_btn: Option<&str>,
    input_val: Option<&str>,
) -> UiaWindowSnapshot {
    let mut nodes = vec![
        node(
            "0.1",
            2,
            UiaControlType::Document,
            "Antigravity",
            None,
            true,
        ),
        node("0.2", 3, UiaControlType::Text, session_title, None, true),
        node("0.3", 3, UiaControlType::Text, keyword, None, true),
        node(
            "0.4",
            3,
            UiaControlType::Edit,
            "Ask Antigravity",
            input_val,
            true,
        ),
    ];
    if let Some(btn) = continue_btn {
        nodes.push(node("0.5", 3, UiaControlType::Button, btn, None, true));
    }
    if let Some(stop) = stop_btn {
        nodes.push(node("0.6", 3, UiaControlType::Button, stop, None, true));
    }
    UiaWindowSnapshot {
        hwnd,
        process_id: 27928,
        process_creation_time: Some("133000000000000001".into()),
        process_name: "Antigravity.exe".to_string(),
        executable_path: r"C:\Users\Demo\AppData\Local\Programs\antigravity\Antigravity.exe"
            .to_string(),
        package_family_name: None,
        window_title: format!("Antigravity — {session_title}"),
        class_name: "Chrome_WidgetWin_1".to_string(),
        bounds: Default::default(),
        is_minimized: false,
        accessibility_tree_exposed: true,
        nodes,
    }
}

fn make_pending(client: ResumeClientKind, title: &str, cwd: &str, due_at: f64) -> PendingResume {
    let folder = cwd.rsplit('\\').next().unwrap_or("Project").to_string();
    PendingResume {
        id: new_id(),
        client,
        execution_mode: CodexExecutionMode::DesktopUia,
        session_id: "sess-target-001".into(),
        task_id: "task-001".into(),
        cwd: cwd.into(),
        interrupted_at: due_at - 600.0,
        reason: "usage_limit_exceeded".into(),
        quota_reset_at: Some(due_at - 140.0),
        reset_time_source: ResetTimeSource::RateLimitTimestamp,
        quota_window_kind: QuotaWindowKind::FiveHour,
        minimal_context: title.into(),
        sandbox_policy: None,
        approval_mode: None,
        model: None,
        codex_cli_version: None,
        retry_count: 0,
        max_retries: 5,
        network_retry_count: 0,
        jitter_delay_secs: Some(120),
        jitter_cycle_anchor: Some((due_at - 140.0) as i64),
        wake_stabilize_until: None,
        next_attempt_at: due_at,
        status: ResumeStatus::WaitingReset,
        can_auto_resume: true,
        scheduler_task_name: None,
        app_server_pid: None,
        app_server_identity: None,
        cli_pid: None,
        fork_count: 0,
        fork_attempted: false,
        parent_session_id: None,
        forked_session_id: None,
        lock_recheck_count: 0,
        manual_retry_requested: false,
        current_run_is_fork: false,
        stdout_log_path: None,
        stderr_log_path: None,
        last_success_event: None,
        completed_at: None,
        last_error_class: None,
        last_error: None,
        checkpoint_completed_steps: Vec::new(),
        checkpoint_pending_steps: Vec::new(),
        requires_manual_fork_approval: false,
        target_app_path: None,
        target_window_title: None,
        target_session_title: Some(title.into()),
        target_task_fingerprint: Some(folder.clone()),
        target_keywords: vec![folder.clone()],
        last_observed_ui_state: None,
        uia_action_dispatched: false,
        uia_dispatched_at: None,
        uia_last_transition_at: None,
        target_project_name: Some(folder),
        target_message_fingerprints: Vec::new(),
        last_active_at: Some(due_at - 600.0),
        uia_recheck_count: 0,
        manual_binding_confirmed: false,
        bound_session_title: None,
        last_verification_summary: None,
    }
}

fn new_test_env(
    initial_t: f64,
) -> (
    Arc<Mutex<f64>>,
    FakePower,
    TaskRegistry,
    Arc<MockUiaBackend>,
    ResumeManager,
    PathBuf,
) {
    let dir = std::env::temp_dir().join(format!("agent-awake-v021-{}", new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let clock = Arc::new(Mutex::new(initial_t));
    let power = FakePower::default();
    let c = clock.clone();
    let reg = TaskRegistry::with_providers(
        Box::new(power.clone()),
        AppConfig::default(),
        Box::new(move || *c.lock().unwrap()),
        Box::new(|pid| Some(format!("proc-{pid}"))),
    );
    let sched = Arc::new(FakeScheduler::default());
    let uia = Arc::new(MockUiaBackend::default());
    let mut mgr = ResumeManager::new(
        dir.join("pending_resumes.json"),
        PathBuf::from(r"C:\AgentAwake\agent-awake.exe"),
        sched,
        uia.clone(),
        Arc::new(AlwaysReadyQuotaChecker),
    );
    mgr.isolate_mutex = true;
    mgr.skip_cwd_exists_check = true;
    mgr.post_switch_wait_ms = 0;
    mgr.disable_live_metadata_enrich = true;
    (clock, power, reg, uia, mgr, dir)
}

// =============================================================================
// 一、UIA 测试 1–10
// =============================================================================

#[test]
fn uia_01_02_codex_and_antigravity_control_tree_audit() {
    let uia = MockUiaBackend::default();
    *uia.codex_windows.lock().unwrap() = vec![codex_win(
        0x1001,
        "Agent Awake UIA Upgrade",
        "Agent-Awake",
        Some("Continue"),
        None,
        Some(""),
        true,
    )];
    *uia.agy_windows.lock().unwrap() = vec![agy_win(
        0x2001,
        "Research Pipeline",
        "DemoRepo",
        Some("重试"),
        None,
        Some(""),
    )];

    let report = run_full_uia_audit(&uia);
    assert_eq!(report.codex.windows_found, 1);
    assert!(report.codex.accessibility_exposed);
    assert_eq!(report.codex.windows[0].detected_continue_buttons.len(), 1);
    assert_eq!(report.codex.windows[0].detected_inputs.len(), 1);

    assert_eq!(report.antigravity.windows_found, 1);
    assert!(report.antigravity.accessibility_exposed);
    assert_eq!(
        report.antigravity.windows[0]
            .detected_continue_buttons
            .len(),
        1
    );
    assert_eq!(report.antigravity.windows[0].detected_inputs.len(), 1);
}

#[test]
fn uia_03_04_06_continue_button_invoke_and_verify_generation() {
    let t0 = 1_800_000_000.0;
    let (clock, power, mut reg, uia, mut mgr, dir) = new_test_env(t0);
    *uia.codex_windows.lock().unwrap() = vec![codex_win(
        0x1010,
        "Refactor Power Manager",
        "Agent-Awake",
        Some("Continue"),
        None,
        Some(""),
        true,
    )];
    mgr.insert_record_for_test(make_pending(
        ResumeClientKind::Codex,
        "Refactor Power Manager",
        r"E:\Work\Agent-Awake",
        t0,
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(
        uia.recorded_actions(),
        vec![MockUiaAction::InvokeButton {
            hwnd: 0x1010,
            button_name: "Continue".into()
        }]
    );
    assert!(
        power.display_active(),
        "UIA 交互验证阶段应临时保持显示器开启"
    );

    // 6 秒后 UIA 验证检测到 Stop generating -> 转入 RUNNING，并释放临时亮屏但保持系统唤醒
    *clock.lock().unwrap() = t0 + 6.0;
    mgr.process_due(t0 + 6.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::Running);
    assert!(power.active(), "RUNNING 期间保持系统防睡眠");
    assert!(
        !power.display_active(),
        "确认 RUNNING 后立即释放临时亮屏请求"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn uia_05_input_fallback_empty_vs_nonempty_draft() {
    let t0 = 1_800_000_000.0;
    let (_clock, _power, mut reg, uia, mut mgr, dir) = new_test_env(t0);

    // 情况 A：输入框非空（用户草稿） -> 必须直接放弃自动输入，转入 MANUAL_INTERVENTION
    *uia.agy_windows.lock().unwrap() = vec![agy_win(
        0x2020,
        "Draft Task",
        "MyRepo",
        None,
        None,
        Some("我还没写完的草稿"),
    )];
    mgr.insert_record_for_test(make_pending(
        ResumeClientKind::AntigravityDesktop,
        "Draft Task",
        r"E:\Work\MyRepo",
        t0,
    ));
    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::WaitingForUser);
    assert_eq!(uia.action_count(), 0, "严禁覆盖用户输入");

    // 情况 B：清空输入框且无 Continue 按钮 -> 自动输入“继续”并发送单次 Enter
    *uia.agy_windows.lock().unwrap() = vec![agy_win(
        0x2020,
        "Draft Task",
        "MyRepo",
        None,
        None,
        Some(""),
    )];
    mgr.request_retry_now(None, t0 + 10.0);
    mgr.process_due(t0 + 10.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(
        uia.recorded_actions(),
        vec![MockUiaAction::SubmitInput {
            hwnd: 0x2020,
            node_id: "0.4".into(),
            text: DEFAULT_UIA_CONTINUE_TEXT.into()
        }]
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn uia_06_already_generating_skips_duplicate_action() {
    let t0 = 1_800_000_000.0;
    let (_clock, _power, mut reg, uia, mut mgr, dir) = new_test_env(t0);
    *uia.codex_windows.lock().unwrap() = vec![codex_win(
        0x1030,
        "Live Session",
        "ProjectX",
        Some("Continue"),
        Some("停止生成"),
        Some(""),
        true,
    )];
    mgr.insert_record_for_test(make_pending(
        ResumeClientKind::Codex,
        "Live Session",
        r"E:\ProjectX",
        t0,
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(
        mgr.records()[0].status,
        ResumeStatus::AlreadyResumedByClient
    );
    assert_eq!(uia.action_count(), 0);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn uia_07_lock_screen_enters_waiting_for_unlock_and_resumes_after_unlock() {
    let t0 = 1_800_000_000.0;
    let (_clock, _power, mut reg, uia, mut mgr, dir) = new_test_env(t0);
    *uia.lock_state.lock().unwrap() = SessionLockState::Locked {
        reason: "WTS_SESSIONSTATE_LOCK".into(),
    };
    *uia.codex_windows.lock().unwrap() = vec![codex_win(
        0x1040,
        "Locked Task",
        "ProjL",
        Some("Continue"),
        None,
        Some(""),
        true,
    )];
    mgr.insert_record_for_test(make_pending(
        ResumeClientKind::Codex,
        "Locked Task",
        r"E:\ProjL",
        t0,
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::WaitingForUnlock);
    assert_eq!(uia.action_count(), 0, "锁屏状态下严禁执行任何 UIA 操作");

    // 用户手动解锁桌面后自动继续 UIA 检测并触发 Continue
    *uia.lock_state.lock().unwrap() = SessionLockState::Unlocked {
        desktop_name: "Default".into(),
    };
    mgr.process_due(t0 + 15.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(uia.action_count(), 1);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn uia_08_multiple_ambiguous_sessions_prevent_wrong_session_send() {
    let t0 = 1_800_000_000.0;
    let (_clock, _power, mut reg, uia, mut mgr, dir) = new_test_env(t0);
    // 同时打开两个都包含相同标题/关键词的 Codex 窗口 -> 必须进入 TARGET_UNVERIFIED，禁止发送
    *uia.codex_windows.lock().unwrap() = vec![
        codex_win(
            0x1051,
            "Same Title",
            "RepoA",
            Some("Continue"),
            None,
            Some(""),
            true,
        ),
        codex_win(
            0x1052,
            "Same Title",
            "RepoA",
            Some("Continue"),
            None,
            Some(""),
            true,
        ),
    ];
    mgr.insert_record_for_test(make_pending(
        ResumeClientKind::Codex,
        "Same Title",
        r"E:\RepoA",
        t0,
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::WaitingForUser);
    assert_eq!(uia.action_count(), 0, "多候选歧义时绝对禁止发送任何内容");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn uia_09_unexposed_tree_or_read_error_never_blind_inputs() {
    let t0 = 1_800_000_000.0;
    let (_clock, _power, mut reg, uia, mut mgr, dir) = new_test_env(t0);

    // 情况 A：Electron 未暴露 Accessibility Tree -> UIA_UNSUPPORTED
    *uia.codex_windows.lock().unwrap() = vec![codex_win(
        0x1060, "No Tree", "RepoB", None, None, None, false,
    )];
    mgr.insert_record_for_test(make_pending(
        ResumeClientKind::Codex,
        "No Tree",
        r"E:\RepoB",
        t0,
    ));
    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::UiaUnsupported);
    assert_eq!(uia.action_count(), 0);

    // 情况 B：COM UIA 读取失败 -> UIA_UNSUPPORTED，严禁盲目输入或回退 CLI
    *uia.fail_inspect.lock().unwrap() = Some("COM UIA 0x80040201".into());
    mgr.request_retry_now(None, t0 + 10.0);
    mgr.process_due(t0 + 10.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::UiaUnsupported);
    assert_eq!(uia.action_count(), 0);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn uia_10_never_resends_continue_when_response_is_slow() {
    let t0 = 1_800_000_000.0;
    let (_clock, _power, mut reg, uia, mut mgr, dir) = new_test_env(t0);
    // 禁用自动转入生成中，模拟应用响应极慢甚至未响应
    *uia.auto_transition_to_generating.lock().unwrap() = false;
    *uia.codex_windows.lock().unwrap() = vec![codex_win(
        0x1070,
        "Slow Session",
        "RepoSlow",
        Some("Continue"),
        None,
        Some(""),
        true,
    )];
    mgr.insert_record_for_test(make_pending(
        ResumeClientKind::Codex,
        "Slow Session",
        r"E:\RepoSlow",
        t0,
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(uia.action_count(), 1);

    // 在 5–25s 观察期内多次轮询，绝不能再次点击或发送“继续”
    for dt in [6.0, 12.0, 18.0, 26.0] {
        mgr.process_due(t0 + dt, &cfg, &mut reg);
        assert_eq!(uia.action_count(), 1, "dt={dt}s 时绝不可重复发送继续指令");
    }
    assert_eq!(mgr.records()[0].status, ResumeStatus::UiaTimeout);

    let _ = std::fs::remove_dir_all(dir);
}

// =============================================================================
// 二、睡眠策略与主界面/右上角/托盘状态同步测试 1–7
// =============================================================================

#[test]
fn sleep_policy_01_to_07_sync_and_api_failure_rollback() {
    let t0 = 1_800_000_000.0;
    let (_clock, power, mut reg, _uia, _mgr, dir) = new_test_env(t0);
    let mut tracker = UiEventTracker::new(6);

    // 初始空闲 -> AUTO_IDLE，托盘灰色
    let s0 = reg.snapshot(&[]);
    tracker.observe(&s0);
    assert_eq!(s0.effective_power_state, EffectivePowerState::AutoIdle);
    assert_eq!(s0.tray_color, TrayColor::Gray);
    assert_eq!(overall_status_badge(&s0), "空闲 · 允许睡眠");
    assert_eq!(format_tooltip(&s0), "Agent Awake - 空闲，允许睡眠");
    assert!(!power.active());

    // 1-4: 切换到「保持唤醒（不休眠，允许息屏）」（即使有效任务数为 0！）
    reg.set_sleep_policy(QuotaWaitMode::ReliableResume, &[])
        .unwrap();
    assert!(power.active(), "Windows 电源请求必须立即生效");
    assert!(
        !power.display_active(),
        "保持唤醒仅禁止系统睡眠，不得开启 DisplayRequired"
    );
    let s1 = reg.snapshot(&[]);
    assert_eq!(s1.total_active_tasks, 0);
    assert_eq!(
        s1.effective_power_state,
        EffectivePowerState::ManualKeepAwake
    );
    assert_eq!(s1.tray_color, TrayColor::Green);
    assert_eq!(overall_status_badge(&s1), "保持唤醒 · 允许息屏");
    assert_eq!(format_tooltip(&s1), "Agent Awake - 保持唤醒，允许息屏");
    assert_eq!(
        s1.prevent_reason,
        "Windows 系统睡眠已禁止，显示器允许正常关闭。"
    );

    // 5: 切换回「节能睡眠」-> 立即撤销防睡眠请求
    reg.set_sleep_policy(QuotaWaitMode::EnergySaving, &[])
        .unwrap();
    assert!(!power.active());
    let s2 = reg.snapshot(&[]);
    assert_eq!(s2.effective_power_state, EffectivePowerState::AutoIdle);
    assert_eq!(s2.tray_color, TrayColor::Gray);
    assert_eq!(overall_status_badge(&s2), "空闲 · 允许睡眠");

    // 6: 有任务运行时，即使手动策略为节能（取消保持唤醒），也不会提前睡眠
    let ev = AgentEventPayload {
        agent: AgentKind::Codex,
        session_id: "c-run".into(),
        event_name: "UserPromptSubmit".into(),
        state: Some(TaskState::RunningReasoning),
        source: DetectionSource::ReliableHook,
        title: Some("Running Task".into()),
        cwd: Some(r"E:\Work".into()),
        detail: None,
        process_id: Some(100),
        background_pids: vec![],
        event_time: Some(t0),
        quota_reset_at: None,
        reset_time_source: None,
        quota_window_kind: None,
        error_message: None,
        fully_idle: None,
        model: None,
        client_kind: Some(ResumeClientKind::Codex),
        execution_mode: Some(CodexExecutionMode::DesktopUia),
    };
    reg.ingest_event(ev, &[]);
    reg.set_sleep_policy(QuotaWaitMode::ReliableResume, &[])
        .unwrap();
    reg.set_sleep_policy(QuotaWaitMode::EnergySaving, &[])
        .unwrap();
    assert!(power.active(), "有任务运行时取消手动保持不得提前释放防睡眠");
    assert_eq!(
        reg.snapshot(&[]).effective_power_state,
        EffectivePowerState::TaskKeepAwake
    );

    // 模拟任务结束后验证 Windows API 失败回滚逻辑
    reg.shutdown();
    power.set_fail_with_error("PowerSetRequest(SystemRequired) 失败 (Win32 错误码 5)");
    let err = reg
        .set_sleep_policy(QuotaWaitMode::ReliableResume, &[])
        .unwrap_err();
    assert!(err.contains("错误码 5"));
    assert_eq!(
        reg.config.quota_wait_mode,
        QuotaWaitMode::EnergySaving,
        "API 失败时必须回滚保留原策略"
    );
    let sf = reg.snapshot(&[]);
    assert_eq!(
        sf.effective_power_state,
        EffectivePowerState::PowerRequestFailed
    );
    assert_eq!(sf.tray_color, TrayColor::Red);
    assert_eq!(overall_status_badge(&sf), "电源请求失败");
    assert!(format_tooltip(&sf).contains("电源请求失败"));

    let _ = std::fs::remove_dir_all(dir);
}

// =============================================================================
// 三、自定义临时保持唤醒测试 1–6
// =============================================================================

#[test]
fn temp_hold_01_to_06_custom_hours_restart_persistence_and_independence() {
    let t0 = 1_800_000_000.0;
    let (clock, power, mut reg, _uia, _mgr, dir) = new_test_env(t0);
    let cfg_path = dir.join("config.json");

    // 1: 输入校验（只允许 1–24 整数）
    assert!(reg.set_temp_hold_hours(0, &[]).is_err());
    assert!(reg.set_temp_hold_hours(25, &[]).is_err());
    #[cfg(windows)]
    {
        use agent_awake::ui::dialogs::parse_temp_hold_hours_input;
        assert_eq!(parse_temp_hold_hours_input("2"), Ok(2));
        assert_eq!(parse_temp_hold_hours_input("24"), Ok(24));
        assert!(parse_temp_hold_hours_input("0").is_err());
        assert!(parse_temp_hold_hours_input("25").is_err());
        assert!(parse_temp_hold_hours_input("1.5").is_err());
        assert!(parse_temp_hold_hours_input("").is_err());
    }

    // 设置 2 小时
    let until = reg.set_temp_hold_hours(2, &[]).unwrap();
    assert!((until - (t0 + 7200.0)).abs() < 1.0);
    assert!(power.active());
    assert!(!power.display_active(), "临时保持只禁系统睡眠，允许息屏");
    let snap = reg.snapshot(&[]);
    assert_eq!(
        snap.effective_power_state,
        EffectivePowerState::TemporaryKeepAwake
    );
    assert_eq!(format_temp_hold_remaining(&snap), "2 小时");
    reg.config.save_to(&cfg_path).unwrap();

    // 3: 模拟 40 分钟后重启程序 -> 必须恢复剩余 ~80 分钟，绝不能重置为完整 2 小时！
    let t_restart = t0 + 2400.0;
    let reloaded_cfg = AppConfig::load_from(&cfg_path);
    let p2 = FakePower::default();
    let reg2 = TaskRegistry::with_providers(
        Box::new(p2.clone()),
        reloaded_cfg,
        Box::new(move || t_restart),
        Box::new(|_| Some("p".into())),
    );
    assert!(p2.active());
    let snap2 = reg2.snapshot(&[]);
    assert_eq!(
        snap2.effective_power_state,
        EffectivePowerState::TemporaryKeepAwake
    );
    assert_eq!(format_temp_hold_remaining(&snap2), "1 小时 20 分");

    // 3b: 模拟超过 2 小时后重启 -> 立即恢复原睡眠策略，不保持唤醒
    let t_expired = t0 + 7300.0;
    let reloaded_cfg_exp = AppConfig::load_from(&cfg_path);
    let p3 = FakePower::default();
    let reg3 = TaskRegistry::with_providers(
        Box::new(p3.clone()),
        reloaded_cfg_exp,
        Box::new(move || t_expired),
        Box::new(|_| Some("p".into())),
    );
    assert!(!p3.active(), "重启时若已到期必须立即恢复原策略");
    assert_eq!(reg3.config.quota_wait_mode, QuotaWaitMode::EnergySaving);
    assert!(reg3.manual_hold_until.is_none());

    // 6: 与任务防睡眠独立：临时保持到期时仍有任务运行 -> 任务防睡眠继续接管；任务提前完成 -> 临时保持继续有效！
    let ev = AgentEventPayload {
        agent: AgentKind::Codex,
        session_id: "c-ind".into(),
        event_name: "UserPromptSubmit".into(),
        state: Some(TaskState::RunningTool),
        source: DetectionSource::ReliableHook,
        title: Some("Long Build".into()),
        cwd: None,
        detail: None,
        process_id: Some(777),
        background_pids: vec![],
        event_time: Some(t0),
        quota_reset_at: None,
        reset_time_source: None,
        quota_window_kind: None,
        error_message: None,
        fully_idle: None,
        model: None,
        client_kind: Some(ResumeClientKind::Codex),
        execution_mode: Some(CodexExecutionMode::DesktopUia),
    };
    reg.ingest_event(ev, &[]);
    // 提前完成任务（经过 30s 复核）-> 临时保持仍未到期，继续保持唤醒！
    let stop_ev = AgentEventPayload {
        agent: AgentKind::Codex,
        session_id: "c-ind".into(),
        event_name: "Stop".into(),
        state: None,
        source: DetectionSource::ReliableHook,
        title: None,
        cwd: None,
        detail: None,
        process_id: Some(777),
        background_pids: vec![],
        event_time: Some(t0 + 10.0),
        quota_reset_at: None,
        reset_time_source: None,
        quota_window_kind: None,
        error_message: None,
        fully_idle: Some(true),
        model: None,
        client_kind: Some(ResumeClientKind::Codex),
        execution_mode: Some(CodexExecutionMode::DesktopUia),
    };
    reg.ingest_event(stop_ev, &[]);
    *clock.lock().unwrap() = t0 + 50.0;
    reg.tick(&[]);
    assert!(power.active(), "任务提前完成不得擅自结束用户的临时保持时间");
    assert_eq!(
        reg.snapshot(&[]).effective_power_state,
        EffectivePowerState::TemporaryKeepAwake
    );

    // 临时 UIA 亮屏释放绝不撤销用户的临时保持/手动保持防睡眠
    reg.set_uia_display_wake(true, "uia test").unwrap();
    reg.set_uia_display_wake(false, "").unwrap();
    assert!(
        power.active(),
        "释放临时 DisplayRequired 绝不能撤销 SystemRequired"
    );

    // 5: 提前取消 -> 立即恢复原策略并释放电源请求
    reg.clear_manual_hold_with_pending(&[]);
    assert!(!power.active());
    assert_eq!(reg.config.quota_wait_mode, QuotaWaitMode::EnergySaving);

    // 4: 到期自动恢复原策略（验证原策略为保持唤醒时也能恢复为保持唤醒）
    reg.set_sleep_policy(QuotaWaitMode::ReliableResume, &[])
        .unwrap();
    reg.set_temp_hold_hours(1, &[]).unwrap();
    *clock.lock().unwrap() = t0 + 50.0 + 3605.0;
    reg.tick(&[]);
    assert!(reg.manual_hold_until.is_none());
    assert_eq!(
        reg.config.quota_wait_mode,
        QuotaWaitMode::ReliableResume,
        "到期后必须自动恢复开启临时保持前的原策略"
    );
    assert!(power.active());

    let _ = std::fs::remove_dir_all(dir);
}

// =============================================================================
// 四、日志清除测试 1–5
// =============================================================================

#[test]
fn logs_01_to_05_clear_logs_preserves_config_and_tasks_and_keeps_writing() {
    let dir = std::env::temp_dir().join(format!("agent-awake-logs-{}", new_id()));
    let logs_dir = dir.join("logs");
    std::fs::create_dir_all(&logs_dir).unwrap();

    let cfg_path = dir.join("config.json");
    let pending_path = dir.join("pending_resumes.json");
    let main_log = logs_dir.join("agent-awake.log");
    let rot1 = logs_dir.join("agent-awake.log.1");
    let resume_log = logs_dir.join("resume-old.stdout.log");

    let cfg = AppConfig {
        quota_wait_mode: QuotaWaitMode::ReliableResume,
        ..Default::default()
    };
    cfg.save_to(&cfg_path).unwrap();
    std::fs::write(&pending_path, r#"[{"id":"keep-me"}]"#).unwrap();
    std::fs::write(&main_log, "[OLD] historical log line\n").unwrap();
    std::fs::write(&rot1, "[OLD] rotated log\n").unwrap();
    std::fs::write(&resume_log, "[OLD] resume stdout\n").unwrap();

    let cleared = clear_logs_in_dir(&logs_dir, &main_log).unwrap();
    assert!(cleared >= 3, "应清理主日志、轮转日志与历史续跑日志");

    // 2 & 5: 旧内容已清空，且写入了新的清除操作审计日志，可继续正常写入
    let new_content = std::fs::read_to_string(&main_log).unwrap();
    assert!(!new_content.contains("[OLD] historical log line"));
    assert!(new_content.contains("用户已手动清除历史日志"));
    assert!(!rot1.exists(), "轮转历史日志必须已删除");
    assert!(!resume_log.exists(), "历史续跑日志必须已删除");

    // 3 & 4: 配置文件与任务状态文件完整保留
    assert!(cfg_path.exists());
    assert_eq!(
        AppConfig::load_from(&cfg_path).quota_wait_mode,
        QuotaWaitMode::ReliableResume
    );
    assert_eq!(
        std::fs::read_to_string(&pending_path).unwrap(),
        r#"[{"id":"keep-me"}]"#
    );

    let _ = std::fs::remove_dir_all(dir);
}
