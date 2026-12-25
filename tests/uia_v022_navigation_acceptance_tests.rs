//! Agent Awake v0.2.2 专项验收测试套件（完整覆盖 12 项核心场景）：
//! 1. Codex Desktop（顶层标题 `ChatGPT` + `OpenAI.Codex_*`）已打开目标会话 -> 正常识别并续跑；
//! 2. Codex 当前停留在其他会话 -> 主动搜索侧边栏并切换回目标会话 -> 切换后四态复核通过再续跑；
//! 3. 普通 ChatGPT Desktop 与 Codex Desktop 并存 -> 拒绝普通 ChatGPT，绝不误发；
//! 4. 目标窗口最小化 -> 恢复最小化后再定位并核验；
//! 5. 四态语义验证：Thread ID `UNAVAILABLE` vs 明确 `MISMATCHED`；
//! 6. 同名会话歧义保护（无项目区分时硬禁止发送；有项目区分时精准选中）；
//! 7. 暂时找不到目标会话 -> 保留原任务与 Thread ID -> 有限本地只读复查 (3 次) -> `WAITING_FOR_USER`；
//! 8. 手动「绑定当前会话」后重新核验并恢复自动续跑；
//! 9. 2 个待恢复任务独立管理（定位不发送 / 单独取消 / 单独重试不绕过额度限制）；
//! 10. 全局 UIA 操作互斥 + 用户正在操作桌面时延后自动输入；
//! 11. 单次发送后进入 `VERIFYING_GENERATION -> RUNNING`，绝不重复发送；
//! 12. 严禁把顶层窗口标题 `ChatGPT` 当作当前会话标题。

use agent_awake::config::AppConfig;
use agent_awake::models::*;
use agent_awake::power::FakePower;
use agent_awake::registry::TaskRegistry;
use agent_awake::resume::{
    AlwaysReadyQuotaChecker, LiveQuotaChecker, QuotaChecker, ResumeManager, MAX_UIA_RECHECKS,
};
use agent_awake::scheduler::FakeScheduler;
use agent_awake::uia::{
    adapter_for, AppIdentityVerdict, FieldMatchState, MockUiaAction, MockUiaBackend,
    TargetSessionSpec, UiaControlType, UiaNodeInfo, UiaRect, UiaWindowSnapshot,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[allow(clippy::too_many_arguments)]
fn mk_node(
    id: &str,
    depth: usize,
    ct: UiaControlType,
    name: &str,
    role: &str,
    bounds: UiaRect,
    value: Option<&str>,
    selected: bool,
    selectable: bool,
) -> UiaNodeInfo {
    UiaNodeInfo {
        node_id: id.into(),
        depth,
        control_type: ct,
        name: name.into(),
        automation_id: String::new(),
        class_name: String::new(),
        aria_role: role.into(),
        value: value.map(String::from),
        bounds,
        is_enabled: true,
        is_offscreen: false,
        has_invoke: matches!(
            ct,
            UiaControlType::Button | UiaControlType::Hyperlink | UiaControlType::ListItem
        ),
        has_value: ct == UiaControlType::Edit,
        value_read_only: ct != UiaControlType::Edit,
        has_text: matches!(ct, UiaControlType::Edit | UiaControlType::Document),
        has_legacy: true,
        has_selection_item: selectable,
        is_selected: selected,
        has_expand_collapse: false,
        is_expanded: None,
        has_scroll_item: selectable,
    }
}

/// 构造逼真的 OpenAI Codex Desktop 窗口（窗口标题就是 `ChatGPT`，包族名 `OpenAI.Codex_2p2nqsd0c76g0`）。
fn real_codex_desktop_window(
    hwnd: isize,
    active_title: &str,
    project: &str,
    sidebar_items: &[(&str, &str, bool)], // (node_id, label, is_selected)
    continue_btn: Option<&str>,
    minimized: bool,
    thread_id_in_ui: Option<&str>,
) -> UiaWindowSnapshot {
    let mut nodes = vec![
        mk_node(
            "0.1",
            2,
            UiaControlType::Document,
            "Codex",
            "document",
            UiaRect {
                left: 0,
                top: 0,
                right: 1400,
                bottom: 900,
            },
            None,
            false,
            false,
        ),
        // 右侧主会话顶部标题
        mk_node(
            "0.2",
            3,
            UiaControlType::Text,
            active_title,
            "heading",
            UiaRect {
                left: 420,
                top: 45,
                right: 980,
                bottom: 80,
            },
            None,
            false,
            false,
        ),
        // 右侧主会话项目与消息内容
        mk_node(
            "0.3",
            3,
            UiaControlType::Text,
            &format!("项目 {project} 正在执行任务"),
            "",
            UiaRect {
                left: 420,
                top: 140,
                right: 1200,
                bottom: 200,
            },
            None,
            false,
            false,
        ),
        // 真实的中文输入框
        mk_node(
            "0.4",
            3,
            UiaControlType::Edit,
            "和 Codex 一起工作",
            "textbox",
            UiaRect {
                left: 420,
                top: 760,
                right: 1280,
                bottom: 840,
            },
            Some(""),
            false,
            false,
        ),
    ];

    if let Some(tid) = thread_id_in_ui {
        nodes.push(mk_node(
            "0.tid",
            3,
            UiaControlType::Text,
            tid,
            "",
            UiaRect {
                left: 420,
                top: 90,
                right: 700,
                bottom: 110,
            },
            None,
            false,
            false,
        ));
    }

    if let Some(btn) = continue_btn {
        nodes.push(mk_node(
            "0.btn",
            3,
            UiaControlType::Button,
            btn,
            "button",
            UiaRect {
                left: 820,
                top: 690,
                right: 920,
                bottom: 725,
            },
            None,
            false,
            false,
        ));
    }

    // 左侧导航栏中的历史会话列表（left < 350）
    for (idx, (nid, lbl, is_sel)) in sidebar_items.iter().enumerate() {
        let top = 120 + (idx as i32) * 36;
        nodes.push(mk_node(
            nid,
            4,
            UiaControlType::ListItem,
            lbl,
            "listitem",
            UiaRect {
                left: 20,
                top,
                right: 260,
                bottom: top + 30,
            },
            None,
            *is_sel,
            true,
        ));
    }

    UiaWindowSnapshot {
        hwnd,
        process_id: 17984,
        process_creation_time: Some("133800000000000000".into()),
        process_name: "ChatGPT.exe".into(),
        executable_path:
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1120.6357.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe"
                .into(),
        package_family_name: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
        window_title: "ChatGPT".into(),
        class_name: "Chrome_WidgetWin_1".into(),
        bounds: UiaRect { left: 0, top: 0, right: 1400, bottom: 900 },
        is_minimized: minimized,
        accessibility_tree_exposed: !minimized,
        nodes,
    }
}

/// 构造普通 ChatGPT Desktop 窗口（无 OpenAI.Codex 包族名，无 Codex 输入框特征）-> 必须严格拒绝！
fn plain_chatgpt_desktop_window(hwnd: isize, active_title: &str) -> UiaWindowSnapshot {
    UiaWindowSnapshot {
        hwnd,
        process_id: 22222,
        process_creation_time: Some("133800000000000009".into()),
        process_name: "ChatGPT.exe".into(),
        executable_path:
            r"C:\Program Files\WindowsApps\OpenAI.ChatGPT-Desktop_1.2026.100_x64__2p2nqsd0c76g0\app\ChatGPT.exe"
                .into(),
        package_family_name: Some("OpenAI.ChatGPT-Desktop_2p2nqsd0c76g0".into()),
        window_title: "ChatGPT".into(),
        class_name: "Chrome_WidgetWin_1".into(),
        bounds: UiaRect { left: 0, top: 0, right: 1200, bottom: 800 },
        is_minimized: false,
        accessibility_tree_exposed: true,
        nodes: vec![
            mk_node(
                "c.1",
                2,
                UiaControlType::Document,
                "ChatGPT",
                "document",
                UiaRect { left: 0, top: 0, right: 1200, bottom: 800 },
                None,
                false,
                false,
            ),
            mk_node(
                "c.2",
                3,
                UiaControlType::Text,
                active_title,
                "heading",
                UiaRect { left: 300, top: 50, right: 800, bottom: 85 },
                None,
                false,
                false,
            ),
            mk_node(
                "c.3",
                3,
                UiaControlType::Edit,
                "Ask anything",
                "textbox",
                UiaRect { left: 300, top: 700, right: 1000, bottom: 760 },
                Some(""),
                false,
                false,
            ),
        ],
    }
}

fn make_task(
    id: &str,
    session_id: &str,
    title: &str,
    project: &str,
    due_at: f64,
    quota_reset_at: Option<f64>,
) -> PendingResume {
    PendingResume {
        id: id.into(),
        client: ResumeClientKind::Codex,
        execution_mode: CodexExecutionMode::DesktopUia,
        session_id: session_id.into(),
        task_id: format!("task-{id}"),
        cwd: format!(r"E:\Work\{project}"),
        interrupted_at: due_at - 600.0,
        reason: "usage_limit_exceeded".into(),
        quota_reset_at,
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
        target_window_title: Some("ChatGPT".into()),
        target_session_title: Some(title.into()),
        target_task_fingerprint: Some(project.into()),
        target_keywords: vec![project.into(), title.into()],
        last_observed_ui_state: None,
        uia_action_dispatched: false,
        uia_dispatched_at: None,
        uia_last_transition_at: None,
        target_project_name: Some(project.into()),
        target_message_fingerprints: vec![format!("项目 {project} 正在执行任务")],
        last_active_at: Some(due_at - 600.0),
        uia_recheck_count: 0,
        manual_binding_confirmed: false,
        bound_session_title: None,
        last_verification_summary: None,
    }
}

fn new_env(
    t0: f64,
    checker: Arc<dyn QuotaChecker>,
) -> (
    Arc<Mutex<f64>>,
    TaskRegistry,
    Arc<MockUiaBackend>,
    ResumeManager,
    PathBuf,
) {
    let dir = std::env::temp_dir().join(format!("agent-awake-v022-{}", new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let clock = Arc::new(Mutex::new(t0));
    let power = FakePower::default();
    let c = clock.clone();
    let reg = TaskRegistry::with_providers(
        Box::new(power),
        AppConfig::default(),
        Box::new(move || *c.lock().unwrap()),
        Box::new(|pid| Some(format!("proc-{pid}"))),
    );
    let uia = Arc::new(MockUiaBackend::default());
    let mut mgr = ResumeManager::new(
        dir.join("pending_resumes.json"),
        PathBuf::from(r"C:\AgentAwake\agent-awake.exe"),
        Arc::new(FakeScheduler::default()),
        uia.clone(),
        checker,
    );
    mgr.isolate_mutex = true;
    mgr.skip_cwd_exists_check = true;
    mgr.post_switch_wait_ms = 0;
    mgr.uia_recheck_interval_secs = 0.0;
    mgr.disable_live_metadata_enrich = true;
    (clock, reg, uia, mgr, dir)
}

#[test]
fn t01_codex_with_chatgpt_window_title_verifies_and_resumes_directly() {
    let t0 = 1_800_000_000.0;
    let (clock, mut reg, uia, mut mgr, dir) = new_env(t0, Arc::new(AlwaysReadyQuotaChecker));
    *uia.codex_windows.lock().unwrap() = vec![real_codex_desktop_window(
        0x201FA,
        "Refactor Parser Module V2",
        "DemoRepo",
        &[("sb.1", "Refactor Parser Module V2", true)],
        Some("继续"),
        false,
        None,
    )];
    mgr.insert_record_for_test(make_task(
        "t1",
        "01a22917-dfa7-7bc3-8d36-dbee49a69ea6",
        "Refactor Parser Module V2",
        "DemoRepo",
        t0,
        Some(t0 - 120.0),
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(uia.action_count(), 1);

    *clock.lock().unwrap() = t0 + 6.0;
    mgr.process_due(t0 + 6.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::Running);
    assert_eq!(uia.action_count(), 1, "确认进入生成态期间绝不重复发送");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn t02_wrong_active_session_searches_sidebar_switches_verifies_then_resumes() {
    let t0 = 1_800_000_000.0;
    let (clock, mut reg, uia, mut mgr, dir) = new_env(t0, Arc::new(AlwaysReadyQuotaChecker));

    // 当前界面停留在 DocsProject，目标会话是左侧栏里的 DemoRepo
    let initial_win = real_codex_desktop_window(
        0x201FA,
        "Review Architecture Docs",
        "DocsProject",
        &[
            ("sb.docs", "Review Architecture Docs", true),
            ("sb.demo", "Refactor Parser Module V2", false),
        ],
        Some("继续"),
        false,
        None,
    );
    let switched_win = real_codex_desktop_window(
        0x201FA,
        "Refactor Parser Module V2",
        "DemoRepo",
        &[
            ("sb.docs", "Review Architecture Docs", false),
            ("sb.demo", "Refactor Parser Module V2", true),
        ],
        Some("继续"),
        false,
        None,
    );
    *uia.codex_windows.lock().unwrap() = vec![initial_win];
    uia.on_select_switch_map
        .lock()
        .unwrap()
        .insert("Refactor Parser Module V2".into(), switched_win);

    mgr.insert_record_for_test(make_task(
        "t2",
        "01a22917-dfa7-7bc3-8d36-dbee49a69ea6",
        "Refactor Parser Module V2",
        "DemoRepo",
        t0,
        Some(t0 - 120.0),
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    let actions = uia.recorded_actions();
    assert!(
        actions.iter().any(|a| matches!(a, MockUiaAction::SelectSession { node_name, .. } if node_name == "Refactor Parser Module V2")),
        "必须通过原生 UIA SelectionItem/Invoke 切换至目标会话，实际动作: {actions:?}"
    );
    assert!(
        actions.iter().any(|a| matches!(a, MockUiaAction::InvokeButton { button_name, .. } if button_name == "继续")),
        "切换后核验通过应执行单次续跑"
    );

    *clock.lock().unwrap() = t0 + 6.0;
    mgr.process_due(t0 + 6.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::Running);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn t03_plain_chatgpt_desktop_rejected_while_real_codex_accepted() {
    let t0 = 1_800_000_000.0;
    let (_clock, mut reg, uia, mut mgr, dir) = new_env(t0, Arc::new(AlwaysReadyQuotaChecker));
    let adapter = adapter_for(ResumeClientKind::Codex);

    let plain = plain_chatgpt_desktop_window(0x9999, "Refactor Parser Module V2");
    let ime_helper = UiaWindowSnapshot {
        hwnd: 0x302C6,
        process_id: 17984,
        process_creation_time: Some("133800000000000000".into()),
        process_name: "ChatGPT.exe".into(),
        executable_path:
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1120.6357.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe"
                .into(),
        package_family_name: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
        window_title: String::new(),
        class_name: "SoPY_Status".into(),
        bounds: Default::default(),
        is_minimized: false,
        accessibility_tree_exposed: false,
        nodes: vec![],
    };
    let codex = real_codex_desktop_window(
        0x201FA,
        "Refactor Parser Module V2",
        "DemoRepo",
        &[("sb.1", "Refactor Parser Module V2", true)],
        Some("继续"),
        false,
        None,
    );
    assert!(matches!(
        adapter.identify_application(&plain),
        AppIdentityVerdict::Rejected { .. }
    ));
    assert!(
        matches!(
            adapter.identify_application(&ime_helper),
            AppIdentityVerdict::Rejected { .. }
        ),
        "输入法浮窗 SoPY_Status 必须被排除"
    );
    assert!(matches!(
        adapter.identify_application(&codex),
        AppIdentityVerdict::Confirmed { .. }
    ));

    // 即使普通 ChatGPT 与输入法浮窗排在前面，全量窗口枚举必须拒绝它们并精准命中 0x201FA！
    *uia.codex_windows.lock().unwrap() = vec![ime_helper, plain, codex];
    mgr.insert_record_for_test(make_task(
        "t3",
        "01a22917-dfa7-7bc3-8d36-dbee49a69ea6",
        "Refactor Parser Module V2",
        "DemoRepo",
        t0,
        Some(t0 - 120.0),
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(
        uia.recorded_actions(),
        vec![MockUiaAction::InvokeButton {
            hwnd: 0x201FA,
            button_name: "继续".into()
        }],
        "绝不能向普通 ChatGPT Desktop 0x9999 发送任何内容"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn t04_minimized_codex_window_is_restored_then_verified_and_resumed() {
    let t0 = 1_800_000_000.0;
    let (_clock, mut reg, uia, mut mgr, dir) = new_env(t0, Arc::new(AlwaysReadyQuotaChecker));
    *uia.codex_windows.lock().unwrap() = vec![real_codex_desktop_window(
        0x201FA,
        "Refactor Parser Module V2",
        "DemoRepo",
        &[("sb.1", "Refactor Parser Module V2", true)],
        Some("继续"),
        true, // 初始最小化！
        None,
    )];
    mgr.insert_record_for_test(make_task(
        "t4",
        "01a22917-dfa7-7bc3-8d36-dbee49a69ea6",
        "Refactor Parser Module V2",
        "DemoRepo",
        t0,
        Some(t0 - 120.0),
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(uia.action_count(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn t05_four_state_thread_id_unavailable_vs_mismatched_and_no_window_title_confusion() {
    let adapter = adapter_for(ResumeClientKind::Codex);
    let task = make_task(
        "t5",
        "01a22917-dfa7-7bc3-8d36-dbee49a69ea6",
        "Refactor Parser Module V2",
        "DemoRepo",
        1000.0,
        None,
    );
    let spec = TargetSessionSpec::from_pending(&task);

    // Case A：UIA 未暴露 Thread ID -> thread_id == UNAVAILABLE，依靠标题+项目+消息指纹通过核验
    let win_unavail = real_codex_desktop_window(
        0x201FA,
        "Refactor Parser Module V2",
        "DemoRepo",
        &[],
        None,
        false,
        None,
    );
    let rep_a = adapter.verify_active_session(&win_unavail, &spec);
    assert_eq!(rep_a.thread_id.code(), "UNAVAILABLE");
    assert_eq!(rep_a.session_title.code(), "MATCHED");
    assert!(rep_a.is_verified());

    // Case B：UIA 暴露了不同的 Thread ID -> thread_id == MISMATCHED，即使标题相同也硬禁止发送！
    let win_wrong_id = real_codex_desktop_window(
        0x201FA,
        "Refactor Parser Module V2",
        "DemoRepo",
        &[],
        None,
        false,
        Some("99999999-aaaa-bbbb-cccc-dddddddddddd"),
    );
    let rep_b = adapter.verify_active_session(&win_wrong_id, &spec);
    assert!(matches!(rep_b.thread_id, FieldMatchState::Mismatched(_)));
    assert!(
        !rep_b.is_verified(),
        "任何关键字段 MISMATCHED 必须硬禁止通过"
    );

    // Case C：严禁把顶层窗口标题 `ChatGPT` 当作当前会话标题
    let mut bad_task = make_task(
        "t5c",
        "01a22917-dfa7-7bc3-8d36-dbee49a69ea6",
        "ChatGPT",
        "DemoRepo",
        1000.0,
        None,
    );
    bad_task.target_message_fingerprints.clear();
    let bad_spec = TargetSessionSpec::from_pending(&bad_task);
    let win_other = real_codex_desktop_window(
        0x201FA,
        "完全无关的其他对话",
        "OtherRepo",
        &[],
        None,
        false,
        None,
    );
    let rep_c = adapter.verify_active_session(&win_other, &bad_spec);
    assert!(
        !rep_c.is_verified(),
        "绝不可因顶层窗口标题是 ChatGPT 而误判会话匹配"
    );
}

#[test]
fn t06_duplicate_sidebar_titles_blocked_as_ambiguous_never_guesses() {
    let t0 = 1_800_000_000.0;
    let (_clock, mut reg, uia, mut mgr, dir) = new_env(t0, Arc::new(AlwaysReadyQuotaChecker));
    // 当前在无关会话，侧边栏有两个一模一样标题的候选 -> 必须判定 AMBIGUOUS 并进入 WAITING_FOR_USER，绝不乱点乱发！
    *uia.codex_windows.lock().unwrap() = vec![real_codex_desktop_window(
        0x201FA,
        "日常聊天",
        "Misc",
        &[
            ("sb.dup1", "重构核心模块", false),
            ("sb.dup2", "重构核心模块", false),
        ],
        Some("继续"),
        false,
        None,
    )];
    mgr.insert_record_for_test(make_task(
        "t6",
        "01a22917-0000-0000-0000-000000000006",
        "重构核心模块",
        "ProjectZ",
        t0,
        Some(t0 - 100.0),
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::WaitingForUser);
    assert_eq!(
        uia.action_count(),
        0,
        "多同名歧义候选时严格禁止发送任何内容"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn t07_08_not_found_preserves_task_finite_rechecks_then_manual_bind_recovers() {
    let t0 = 1_800_000_000.0;
    let (_clock, mut reg, uia, mut mgr, dir) = new_env(t0, Arc::new(AlwaysReadyQuotaChecker));

    // 当前打开的是完全不同标题的会话，且侧边栏也没有旧任务标题
    *uia.codex_windows.lock().unwrap() = vec![real_codex_desktop_window(
        0x201FA,
        "已被用户重命名的新标题",
        "DemoRepo",
        &[("sb.renamed", "已被用户重命名的新标题", true)],
        Some("继续"),
        false,
        None,
    )];
    mgr.insert_record_for_test(make_task(
        "t7",
        "01a22917-dfa7-7bc3-8d36-dbee49a69ea6",
        "旧的找不到标题",
        "DemoRepo",
        t0,
        Some(t0 - 120.0),
    ));

    let cfg = reg.config.clone();
    // 有限本地只读复查（前 2 次保持非终态 TARGET_UNVERIFIED，第 3 次转入 WAITING_FOR_USER）
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::TargetUnverified);
    assert_eq!(mgr.records()[0].uia_recheck_count, 1);
    assert_eq!(uia.action_count(), 0);

    mgr.process_due(t0 + 1.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::TargetUnverified);
    assert_eq!(mgr.records()[0].uia_recheck_count, 2);

    mgr.process_due(t0 + 2.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::WaitingForUser);
    assert_eq!(mgr.records()[0].uia_recheck_count, MAX_UIA_RECHECKS);
    assert_eq!(
        mgr.records()[0].session_id,
        "01a22917-dfa7-7bc3-8d36-dbee49a69ea6",
        "必须保留原任务与 Thread ID"
    );
    assert_eq!(uia.action_count(), 0);

    // 用户打开目标对话并确认「绑定当前会话」-> 重新核验通过 -> 重新进入续跑流程并成功触发
    let bind_msg = mgr.bind_current_session("t7", t0 + 10.0).unwrap();
    assert!(bind_msg.contains("已被用户重命名的新标题"));
    assert!(mgr.records()[0].manual_binding_confirmed);
    assert_eq!(
        mgr.records()[0].bound_session_title.as_deref(),
        Some("已被用户重命名的新标题")
    );
    assert_eq!(mgr.records()[0].status, ResumeStatus::WaitingReset);

    mgr.process_due(t0 + 10.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(uia.action_count(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn t09_two_pending_tasks_independent_management_and_retry_never_bypasses_quota() {
    let t0 = 1_800_000_000.0;
    let (_clock, mut reg, uia, mut mgr, dir) = new_env(t0, Arc::new(LiveQuotaChecker));

    *uia.codex_windows.lock().unwrap() = vec![real_codex_desktop_window(
        0x201FA,
        "Refactor Parser Module V2",
        "DemoRepo",
        &[
            ("sb.demo", "Refactor Parser Module V2", true),
            ("sb.docs", "Review Architecture Docs", false),
        ],
        Some("继续"),
        false,
        None,
    )];

    // 任务 1 的官方额度重置时间尚未到达（t0 + 3600）
    mgr.insert_record_for_test(make_task(
        "task-demo",
        "01a22917-dfa7-7bc3-8d36-dbee49a69ea6",
        "Refactor Parser Module V2",
        "DemoRepo",
        t0 + 3800.0,
        Some(t0 + 3600.0),
    ));
    mgr.insert_record_for_test(make_task(
        "task-docs",
        "01a20729-1828-7d42-bf94-319362a695ce",
        "Review Architecture Docs",
        "DocsProject",
        t0 + 3800.0,
        Some(t0 + 3600.0),
    ));

    // 1. 「定位目标会话」必须成功核验但绝不发送任何续跑指令！
    let loc_msg = mgr.locate_target_session("task-demo", t0).unwrap();
    assert!(loc_msg.contains("已成功定位并核验目标会话"));
    assert_eq!(uia.action_count(), 0, "定位目标会话绝不可发送任何内容");

    // 2. 单独取消 task-docs 不得影响 task-demo
    assert!(mgr.cancel_one("task-docs"));
    assert_eq!(mgr.records()[1].status, ResumeStatus::Canceled);
    assert_eq!(mgr.records()[0].status, ResumeStatus::WaitingReset);

    // 3. 对尚未到官方重置时间的 task-demo 点击「立即尝试恢复」-> 绝不得绕过额度检查！
    mgr.request_retry_now(Some("task-demo"), t0);
    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(
        mgr.records()[0].status,
        ResumeStatus::WaitingReset,
        "官方额度尚未重置前，手动重试不得绕过额度检查"
    );
    assert_eq!(uia.action_count(), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn t10_global_uia_mutex_and_user_interaction_deferral_prevent_interference() {
    let t0 = 1_800_000_000.0;
    let (_clock, mut reg, uia, mut mgr, dir) = new_env(t0, Arc::new(AlwaysReadyQuotaChecker));
    *uia.codex_windows.lock().unwrap() = vec![real_codex_desktop_window(
        0x201FA,
        "Refactor Parser Module V2",
        "DemoRepo",
        &[],
        None, // 无 Continue 按钮 -> 走输入框回退，需尊重用户键鼠操作防干扰
        false,
        None,
    )];
    mgr.insert_record_for_test(make_task(
        "t10",
        "01a22917-dfa7-7bc3-8d36-dbee49a69ea6",
        "Refactor Parser Module V2",
        "DemoRepo",
        t0,
        Some(t0 - 120.0),
    ));

    let cfg = reg.config.clone();

    // Case A：另一应用持有全局 UIA 互斥锁 -> 延后执行，不失败、不抢焦点
    *uia.busy_operation_lock.lock().unwrap() = true;
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(uia.action_count(), 0);
    assert_eq!(mgr.records()[0].retry_count, 0);
    *uia.busy_operation_lock.lock().unwrap() = false;

    // Case B：用户正在进行键鼠交互 -> 延后自动输入，保持 READY_TO_RESUME，不记失败
    *uia.user_interacting.lock().unwrap() = true;
    mgr.process_due(t0 + 5.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::ReadyToResume);
    assert_eq!(uia.action_count(), 0);
    assert_eq!(mgr.records()[0].retry_count, 0);

    // 用户停止操作后，正常提交单次“继续”并进入 VERIFYING_GENERATION
    *uia.user_interacting.lock().unwrap() = false;
    mgr.process_due(t0 + 12.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(uia.action_count(), 1);
    let _ = std::fs::remove_dir_all(dir);
}
