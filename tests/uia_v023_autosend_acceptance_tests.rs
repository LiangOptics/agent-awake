//! Agent Awake v0.2.3 专项验收测试套件（覆盖实机自动发送「继续」失败的全部根因回归）：
//! 1. Codex 实机结构回归：顶层标题 `ChatGPT`、`RootWebArea` 暴露真实标题、主区含 `"你说："` / `"ChatGPT 说："` 与历史消息 `"正在生成报告"` + 额度提示、输入框为 `ProseMirror` (`value = Some("\n")`) + 禁用 `发送` 按钮 -> 正确识别真实标题、`generating=false`、`empty=true` 并自动提交 `"继续"`；
//! 2. Google Antigravity 实机结构回归：输入框为 `ComboBox` (`"Message input"`)、面包屑含 `"Conversation: ..."` 与 `"Project: ..."`、生成态出现 `Button("Cancel (Ctrl+D)", class="agy-stop-button")` -> 正确识别会话与项目、识别 `ComboBox` 输入框、提交 `"继续"` 并确认进入 `Running`；
//! 3. 长消息正文随机 UUID 不误判 `ThreadID=MISMATCHED`，同时独立 UUID 节点仍严格判 `MISMATCHED`；
//! 4. `extract_clean_title_from_raw` 跳过 `"Files mentioned by the user:"` 模板头；
//! 5. 手动重试 (`manual_retry_requested=true`) 不被自身点击引发的 `user_interacting=true` 误拦，而自动续跑在 `user_interacting=true` 时仍严格延后 (`DeferredUserActive`)。

use agent_awake::codex_monitor::extract_clean_title_from_raw;
use agent_awake::config::AppConfig;
use agent_awake::models::*;
use agent_awake::power::FakePower;
use agent_awake::registry::TaskRegistry;
use agent_awake::resume::{AlwaysReadyQuotaChecker, ResumeManager};
use agent_awake::scheduler::FakeScheduler;
use agent_awake::uia::{
    adapter_for, FieldMatchState, MockUiaAction, MockUiaBackend, TargetSessionSpec, UiaControlType,
    UiaNodeInfo, UiaRect, UiaWindowSnapshot,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[allow(clippy::too_many_arguments)]
fn mk_node(
    id: &str,
    depth: usize,
    ct: UiaControlType,
    name: &str,
    aid: &str,
    cls: &str,
    role: &str,
    bounds: UiaRect,
    value: Option<&str>,
    enabled: bool,
) -> UiaNodeInfo {
    UiaNodeInfo {
        node_id: id.into(),
        depth,
        control_type: ct,
        name: name.into(),
        automation_id: aid.into(),
        class_name: cls.into(),
        aria_role: role.into(),
        value: value.map(String::from),
        bounds,
        is_enabled: enabled,
        is_offscreen: false,
        has_invoke: matches!(ct, UiaControlType::Button | UiaControlType::Hyperlink),
        has_value: matches!(ct, UiaControlType::Edit | UiaControlType::ComboBox),
        value_read_only: !matches!(ct, UiaControlType::Edit | UiaControlType::ComboBox),
        has_text: matches!(
            ct,
            UiaControlType::Edit | UiaControlType::ComboBox | UiaControlType::Document
        ),
        has_legacy: true,
        has_selection_item: false,
        is_selected: false,
        has_expand_collapse: false,
        is_expanded: None,
        has_scroll_item: false,
    }
}

fn new_env(
    t0: f64,
) -> (
    Arc<Mutex<f64>>,
    TaskRegistry,
    Arc<MockUiaBackend>,
    ResumeManager,
    PathBuf,
) {
    let dir = std::env::temp_dir().join(format!("agent-awake-v023-{}", new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let clock = Arc::new(Mutex::new(t0));
    let c = clock.clone();
    let reg = TaskRegistry::with_providers(
        Box::new(FakePower::default()),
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
        Arc::new(AlwaysReadyQuotaChecker),
    );
    mgr.isolate_mutex = true;
    mgr.skip_cwd_exists_check = true;
    mgr.post_switch_wait_ms = 0;
    mgr.uia_recheck_interval_secs = 0.0;
    mgr.disable_live_metadata_enrich = true;
    (clock, reg, uia, mgr, dir)
}

fn make_task(
    id: &str,
    client: ResumeClientKind,
    session_id: &str,
    title: &str,
    project: &str,
    due_at: f64,
) -> PendingResume {
    PendingResume {
        id: id.into(),
        client,
        execution_mode: CodexExecutionMode::DesktopUia,
        session_id: session_id.into(),
        task_id: format!("task-{id}"),
        cwd: format!(r"C:\Work\{project}"),
        interrupted_at: due_at - 600.0,
        reason: "usage_limit_exceeded".into(),
        quota_reset_at: Some(due_at - 120.0),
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
        target_task_fingerprint: Some(project.into()),
        target_keywords: vec![project.into(), title.into()],
        last_observed_ui_state: None,
        uia_action_dispatched: false,
        uia_dispatched_at: None,
        uia_last_transition_at: None,
        target_project_name: Some(project.into()),
        target_message_fingerprints: vec![format!("项目 {project} 修订")],
        last_active_at: Some(due_at - 600.0),
        uia_recheck_count: 0,
        manual_binding_confirmed: false,
        bound_session_title: None,
        last_verification_summary: None,
    }
}

fn live_like_codex_window(hwnd: isize, doc_title: &str, project: &str) -> UiaWindowSnapshot {
    UiaWindowSnapshot {
        hwnd,
        process_id: 16756,
        process_creation_time: Some("133800000000000000".into()),
        process_name: "ChatGPT.exe".into(),
        executable_path:
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1218.6710.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe"
                .into(),
        package_family_name: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
        window_title: "ChatGPT".into(),
        class_name: "Chrome_WidgetWin_1".into(),
        bounds: UiaRect { left: 0, top: 0, right: 2560, bottom: 1390 },
        is_minimized: false,
        accessibility_tree_exposed: true,
        nodes: vec![
            mk_node(
                "0.1",
                2,
                UiaControlType::Document,
                doc_title,
                "RootWebArea",
                "",
                "document",
                UiaRect { left: 0, top: 0, right: 2560, bottom: 1390 },
                None,
                true,
            ),
            // 侧边栏通用文本“最近”和历史对话停止录音按钮，不应污染主会话标题或误判 generating=true
            mk_node(
                "0.sb.1",
                3,
                UiaControlType::Text,
                "最近",
                "",
                "",
                "",
                UiaRect { left: 20, top: 80, right: 200, bottom: 110 },
                None,
                true,
            ),
            mk_node(
                "0.sb.2",
                3,
                UiaControlType::Button,
                "停止录音",
                "",
                "",
                "button",
                UiaRect { left: 20, top: 140, right: 160, bottom: 170 },
                None,
                true,
            ),
            // 主会话常见说话人标签与历史长消息（含“正在生成报告”），不应误抓标题或误判生成中
            mk_node(
                "0.m.1",
                3,
                UiaControlType::Text,
                "你说：",
                "",
                "",
                "heading",
                UiaRect { left: 950, top: 120, right: 1100, bottom: 150 },
                None,
                true,
            ),
            mk_node(
                "0.m.2",
                3,
                UiaControlType::Text,
                "ChatGPT 说：",
                "",
                "",
                "heading",
                UiaRect { left: 950, top: 220, right: 1150, bottom: 250 },
                None,
                true,
            ),
            mk_node(
                "0.m.3",
                3,
                UiaControlType::Text,
                &format!("当前正在生成报告并执行项目 {project} 修订，请稍候"),
                "",
                "",
                "",
                UiaRect { left: 950, top: 320, right: 1800, bottom: 380 },
                None,
                true,
            ),
            // 额度耗尽提示
            mk_node(
                "0.m.q",
                3,
                UiaControlType::Text,
                "你的使用额度已用完，将于 22:20 重置",
                "",
                "",
                "",
                UiaRect { left: 1058, top: 1165, right: 1602, bottom: 1190 },
                None,
                true,
            ),
            // 实机 ProseMirror 输入框，空状态值表现为 "\n"
            mk_node(
                "0.m.inp",
                4,
                UiaControlType::Edit,
                "和 Codex 一起工作",
                "",
                "ProseMirror",
                "textbox",
                UiaRect { left: 998, top: 1265, right: 1888, bottom: 1315 },
                Some("\n"),
                true,
            ),
            // 禁用状态的“发送”按钮
            mk_node(
                "0.m.send",
                4,
                UiaControlType::Button,
                "发送",
                "",
                "",
                "button",
                UiaRect { left: 1858, top: 1325, right: 1893, bottom: 1360 },
                None,
                false,
            ),
        ],
    }
}

fn live_like_antigravity_window(
    hwnd: isize,
    title: &str,
    project: &str,
    generating: bool,
) -> UiaWindowSnapshot {
    let mut nodes = vec![
        mk_node(
            "0.1",
            2,
            UiaControlType::Document,
            &format!("{title} - {project} - Antigravity"),
            "RootWebArea",
            "",
            "document",
            UiaRect {
                left: 40,
                top: 0,
                right: 2552,
                bottom: 1210,
            },
            None,
            true,
        ),
        mk_node(
            "0.bc.p",
            3,
            UiaControlType::Hyperlink,
            &format!("Project: {project}"),
            "",
            "",
            "link",
            UiaRect {
                left: 900,
                top: 10,
                right: 1050,
                bottom: 38,
            },
            None,
            true,
        ),
        mk_node(
            "0.bc.c",
            3,
            UiaControlType::Button,
            &format!("Conversation: {title}"),
            "",
            "",
            "button",
            UiaRect {
                left: 1060,
                top: 10,
                right: 1480,
                bottom: 38,
            },
            None,
            true,
        ),
        mk_node(
            "0.m.1",
            3,
            UiaControlType::Text,
            &format!("项目 {project} 修订进行中"),
            "",
            "",
            "",
            UiaRect {
                left: 900,
                top: 200,
                right: 1800,
                bottom: 260,
            },
            None,
            true,
        ),
        // Antigravity 实机输入框为 ComboBox ("Message input")
        mk_node(
            "0.m.inp",
            4,
            UiaControlType::ComboBox,
            "Message input",
            "",
            "max-h-[300px] rounded-md",
            "combobox",
            UiaRect {
                left: 900,
                top: 1080,
                right: 2100,
                bottom: 1140,
            },
            Some(""),
            true,
        ),
    ];

    if generating {
        nodes.push(mk_node(
            "0.m.stop",
            4,
            UiaControlType::Button,
            "Cancel (Ctrl+D)",
            "",
            "agy-stop-button flex items-center",
            "button",
            UiaRect {
                left: 2060,
                top: 1145,
                right: 2092,
                bottom: 1177,
            },
            None,
            true,
        ));
    }

    UiaWindowSnapshot {
        hwnd,
        process_id: 22736,
        process_creation_time: Some("133800000000000001".into()),
        process_name: "Antigravity.exe".into(),
        executable_path: r"C:\Users\Demo\AppData\Local\Programs\antigravity\Antigravity.exe".into(),
        package_family_name: None,
        window_title: "Agent Awake Auto-Send Upd...".into(),
        class_name: "Chrome_WidgetWin_1".into(),
        bounds: UiaRect {
            left: 40,
            top: 0,
            right: 2552,
            bottom: 1210,
        },
        is_minimized: false,
        accessibility_tree_exposed: true,
        nodes,
    }
}

#[test]
fn v023_t01_codex_live_structure_detects_title_idle_empty_and_sends_continue() {
    let t0 = 1_800_000_000.0;
    let (_clock, mut reg, uia, mut mgr, dir) = new_env(t0);
    let title = "Refactor Parser Module V3";
    let win = live_like_codex_window(0x5050C, title, "paper");

    let adapter = adapter_for(ResumeClientKind::Codex);
    let capture = adapter.capture_active_session(&win);
    assert_eq!(capture.current_session_title.as_deref(), Some(title));
    assert!(
        !capture.is_generating,
        "历史消息含'正在生成'且有额度提示与发送按钮时不可误判生成中"
    );

    let insp = adapter.inspect_ui_state(&win);
    assert!(!insp.is_generating);
    assert!(insp.input_box.is_some());
    assert!(
        insp.summary.contains("empty=true"),
        "ProseMirror 的 '\\n' 应识别为空: {}",
        insp.summary
    );

    *uia.codex_windows.lock().unwrap() = vec![win];
    mgr.insert_record_for_test(make_task(
        "c-live",
        ResumeClientKind::Codex,
        "01a2aca1-fc9d-7111-8888-111111111111",
        title,
        "paper",
        t0,
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(
        uia.recorded_actions(),
        vec![MockUiaAction::SubmitInput {
            hwnd: 0x5050C,
            node_id: "0.m.inp".into(),
            text: "继续".into(),
        }]
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn v023_t02_antigravity_combobox_input_and_cancel_stop_button_verified() {
    let t0 = 1_800_000_000.0;
    let (clock, mut reg, uia, mut mgr, dir) = new_env(t0);
    let title = "Agent Awake Auto-Send Update";
    let win = live_like_antigravity_window(0x200948, title, "PC", false);

    let adapter = adapter_for(ResumeClientKind::AntigravityDesktop);
    let capture = adapter.capture_active_session(&win);
    assert_eq!(capture.current_session_title.as_deref(), Some(title));
    assert_eq!(capture.project_hint.as_deref(), Some("PC"));
    assert!(!capture.is_generating);

    let insp = adapter.inspect_ui_state(&win);
    assert_eq!(
        insp.input_box
            .as_ref()
            .map(|n| (n.control_type, n.name.as_str())),
        Some((UiaControlType::ComboBox, "Message input"))
    );

    *uia.agy_windows.lock().unwrap() = vec![win];
    // 模拟真实 Antigravity 生成状态出现 Cancel (Ctrl+D) 停止按钮
    *uia.auto_transition_to_generating.lock().unwrap() = false;

    mgr.insert_record_for_test(make_task(
        "a-live",
        ResumeClientKind::AntigravityDesktop,
        "c9860bf4-66d2-45ea-b675-dfc3231837e4",
        title,
        "PC",
        t0,
    ));

    let cfg = reg.config.clone();
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(
        uia.recorded_actions(),
        vec![MockUiaAction::SubmitInput {
            hwnd: 0x200948,
            node_id: "0.m.inp".into(),
            text: "继续".into(),
        }]
    );

    // 切换模拟窗口为生成中（含 Cancel (Ctrl+D) / agy-stop-button）
    *uia.agy_windows.lock().unwrap() =
        vec![live_like_antigravity_window(0x200948, title, "PC", true)];
    *clock.lock().unwrap() = t0 + 6.0;
    mgr.process_due(t0 + 6.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::Running);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn v023_t03_random_uuid_in_long_message_is_not_mismatched_while_explicit_uuid_is() {
    let adapter = adapter_for(ResumeClientKind::Codex);
    let task = make_task(
        "uuid-check",
        ResumeClientKind::Codex,
        "01a2aca1-fc9d-7111-8888-111111111111",
        "Refactor Parser Module V3",
        "paper",
        1000.0,
    );
    let spec = TargetSessionSpec::from_pending(&task);

    // 长消息正文里偶然出现的随机 UUID（长度 > 64 且无 thread/session URL 前缀）-> 应判定 UNAVAILABLE 而非 MISMATCHED
    let mut win_prose = live_like_codex_window(0x5050C, "Refactor Parser Module V3", "paper");
    win_prose.nodes.push(mk_node(
        "0.m.rand",
        3,
        UiaControlType::Text,
        "已经核对日志文件 output-99999999-aaaa-bbbb-cccc-dddddddddddd.json 并确认全部章节数据完整无误，请继续检查第三章。",
        "",
        "",
        "",
        UiaRect { left: 950, top: 450, right: 1800, bottom: 520 },
        None,
        true,
    ));
    let rep_prose = adapter.verify_active_session(&win_prose, &spec);
    assert_eq!(rep_prose.thread_id.code(), "UNAVAILABLE");
    assert!(rep_prose.is_verified());

    // 独立暴露的其他 UUID 节点 -> 仍须严格判 MISMATCHED 并硬禁止发送
    let mut win_explicit = live_like_codex_window(0x5050C, "Refactor Parser Module V3", "paper");
    win_explicit.nodes.push(mk_node(
        "0.m.tid",
        3,
        UiaControlType::Text,
        "99999999-aaaa-bbbb-cccc-dddddddddddd",
        "",
        "",
        "",
        UiaRect {
            left: 950,
            top: 90,
            right: 1300,
            bottom: 120,
        },
        None,
        true,
    ));
    let rep_explicit = adapter.verify_active_session(&win_explicit, &spec);
    assert!(matches!(
        rep_explicit.thread_id,
        FieldMatchState::Mismatched(_)
    ));
    assert!(!rep_explicit.is_verified());
}

#[test]
fn v023_t04_extract_clean_title_skips_files_mentioned_template_header() {
    let raw1 = "# Files mentioned by the user:\n\nRefactor Parser Module V3\n后续正文内容";
    assert_eq!(
        extract_clean_title_from_raw(raw1).as_deref(),
        Some("Refactor Parser Module V3")
    );
    let raw2 = "Files mentioned by the user:\nAudit Workspace Directory";
    assert_eq!(
        extract_clean_title_from_raw(raw2).as_deref(),
        Some("Audit Workspace Directory")
    );
    let raw3 = "Files pasted by the user:\n重构数据分析脚本";
    assert_eq!(
        extract_clean_title_from_raw(raw3).as_deref(),
        Some("重构数据分析脚本")
    );
}

#[test]
fn v023_t05_manual_retry_bypasses_idle_defer_while_auto_resume_still_defers() {
    let t0 = 1_800_000_000.0;
    let (_clock, mut reg, uia, mut mgr, dir) = new_env(t0);
    let title = "Refactor Parser Module V3";
    *uia.codex_windows.lock().unwrap() = vec![live_like_codex_window(0x5050C, title, "paper")];
    *uia.user_interacting.lock().unwrap() = true;

    mgr.insert_record_for_test(make_task(
        "m1",
        ResumeClientKind::Codex,
        "01a2aca1-fc9d-7111-8888-111111111111",
        title,
        "paper",
        t0,
    ));

    let cfg = reg.config.clone();
    // 1. 无人值守自动续跑：用户正在键鼠交互 -> 严格延后，不抢焦点
    mgr.process_due(t0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::ReadyToResume);
    assert_eq!(uia.send_action_count(), 0);

    // 2. 用户手动点击「立即尝试恢复」：跳过自身点击引起的 2 秒防干扰 -> 顺利提交「继续」
    assert_eq!(mgr.request_retry_now(Some("m1"), t0 + 1.0), 1);
    mgr.process_due(t0 + 1.0, &cfg, &mut reg);
    assert_eq!(mgr.records()[0].status, ResumeStatus::VerifyingGeneration);
    assert_eq!(uia.send_action_count(), 1);
    let _ = std::fs::remove_dir_all(dir);
}
