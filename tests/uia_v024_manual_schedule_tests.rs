//! Agent Awake v0.2.4 专项验收测试套件：手动新建自动唤醒与恢复任务（自定义启动时间）。
//! 1. `parse_user_schedule_time` 覆盖相对时间、HH:MM 当日与次日顺延、完整日期时间及非法/越界拒绝；
//! 2. 取消全部任务后重新新建 Codex 定时任务：0 Jitter、`UserScheduled`、创建 WakeToRun 计划任务并支持持久化重载；
//! 3. 到点自动唤醒恢复闭环（Codex Desktop）：到点前绝不触发，到点后自动提交「继续」并进入 `Running`；
//! 4. 手动新建 Google Antigravity Desktop 定时任务（`ComboBox` 输入框）：到点后自动提交「继续」并经 `Cancel (Ctrl+D)` 验证进入 `Running`；
//! 5. 手动定时超过 24 小时（如 48 小时后）仍成功创建 `WakeToRun` 计划任务，而自动额度任务仍受 24 小时上限保护。

use agent_awake::config::AppConfig;
use agent_awake::models::*;
use agent_awake::power::FakePower;
use agent_awake::registry::{QuotaInterruptionEvent, TaskRegistry};
use agent_awake::resume::{AlwaysReadyQuotaChecker, ResumeManager};
use agent_awake::scheduler::FakeScheduler;
use agent_awake::uia::{
    MockUiaAction, MockUiaBackend, UiaControlType, UiaNodeInfo, UiaRect, UiaWindowSnapshot,
};
use chrono::{Local, TimeZone};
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

#[allow(clippy::type_complexity)]
fn new_env(
    t0: f64,
) -> (
    Arc<Mutex<f64>>,
    TaskRegistry,
    Arc<FakeScheduler>,
    Arc<MockUiaBackend>,
    ResumeManager,
    PathBuf,
) {
    let dir = std::env::temp_dir().join(format!("agent-awake-v024-{}", new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let clock = Arc::new(Mutex::new(t0));
    let c = clock.clone();
    let reg = TaskRegistry::with_providers(
        Box::new(FakePower::default()),
        AppConfig::default(),
        Box::new(move || *c.lock().unwrap()),
        Box::new(|pid| Some(format!("proc-{pid}"))),
    );
    let sched = Arc::new(FakeScheduler::default());
    let uia = Arc::new(MockUiaBackend::default());
    let mut mgr = ResumeManager::new(
        dir.join("pending_resumes.json"),
        PathBuf::from(r"C:\AgentAwake\agent-awake.exe"),
        sched.clone(),
        uia.clone(),
        Arc::new(AlwaysReadyQuotaChecker),
    );
    mgr.isolate_mutex = true;
    mgr.skip_cwd_exists_check = true;
    mgr.post_switch_wait_ms = 0;
    mgr.uia_recheck_interval_secs = 0.0;
    mgr.disable_live_metadata_enrich = true;
    (clock, reg, sched, uia, mgr, dir)
}

fn codex_window(hwnd: isize, title: &str) -> UiaWindowSnapshot {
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
                title,
                "RootWebArea",
                "",
                "document",
                UiaRect { left: 0, top: 0, right: 2560, bottom: 1390 },
                None,
                true,
            ),
            mk_node(
                "0.m.1",
                3,
                UiaControlType::Text,
                "任务已暂停，等待恢复",
                "",
                "",
                "",
                UiaRect { left: 950, top: 300, right: 1600, bottom: 350 },
                None,
                true,
            ),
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

fn agy_window(hwnd: isize, title: &str, project: &str, generating: bool) -> UiaWindowSnapshot {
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
            "0.m.inp",
            4,
            UiaControlType::ComboBox,
            "Message input",
            "",
            "max-h-[300px]",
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
            "agy-stop-button",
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
        window_title: title.into(),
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
fn v024_t01_parse_user_schedule_time_supports_all_formats_and_validates_bounds() {
    let base_dt = Local.with_ymd_and_hms(2026, 12, 27, 10, 0, 0).unwrap();
    let t0 = base_dt.timestamp() as f64;

    // 相对时间
    assert_eq!(parse_user_schedule_time("+30m", t0).unwrap(), t0 + 1800.0);
    assert_eq!(parse_user_schedule_time("45分钟", t0).unwrap(), t0 + 2700.0);
    assert_eq!(parse_user_schedule_time("+2h", t0).unwrap(), t0 + 7200.0);
    assert_eq!(parse_user_schedule_time("1.5h", t0).unwrap(), t0 + 5400.0);
    assert_eq!(
        parse_user_schedule_time("3小时", t0).unwrap(),
        t0 + 10_800.0
    );

    // 当日未来时刻
    let t_same_day = parse_user_schedule_time("12:30", t0).unwrap();
    assert_eq!(t_same_day, t0 + 9000.0);

    // 今日已过时刻 -> 自动顺延至明日
    let t_next_day = parse_user_schedule_time("08:00", t0).unwrap();
    let next_expected = Local
        .with_ymd_and_hms(2026, 12, 28, 8, 0, 0)
        .unwrap()
        .timestamp() as f64;
    assert_eq!(t_next_day, next_expected);

    // 完整日期时间
    let t_full = parse_user_schedule_time("2026-12-29 09:15", t0).unwrap();
    let full_expected = Local
        .with_ymd_and_hms(2026, 12, 29, 9, 15, 0)
        .unwrap()
        .timestamp() as f64;
    assert_eq!(t_full, full_expected);

    // 非法 / 过去 / 超 7 天
    assert!(parse_user_schedule_time("2026-12-27 09:00", t0).is_err());
    assert!(parse_user_schedule_time("2027-01-10 09:00", t0).is_err());
    assert!(parse_user_schedule_time("not-a-time", t0).is_err());
    assert!(parse_user_schedule_time("", t0).is_err());
}

#[test]
fn v024_t02_cancel_all_then_recreate_manual_task_persists_and_schedules_exact_time() {
    let t0 = 1_800_000_000.0;
    let (_clock, reg, sched, uia, mut mgr, dir) = new_env(t0);
    let cfg = reg.config.clone();

    // 先入队一个自动任务，然后模拟用户点「取消全部」
    mgr.enqueue_quota_event(
        QuotaInterruptionEvent {
            client: ResumeClientKind::Codex,
            execution_mode: CodexExecutionMode::DesktopUia,
            session_id: "sess-old".into(),
            task_id: "task-old".into(),
            cwd: r"C:\Work\Demo".into(),
            interrupted_at: t0 - 60.0,
            reason: "usage_limit_exceeded".into(),
            quota_reset_at: Some(t0 + 600.0),
            reset_time_source: ResetTimeSource::RateLimitTimestamp,
            quota_window_kind: QuotaWindowKind::FiveHour,
            minimal_context: "Old Task".into(),
            model: None,
        },
        &cfg,
        t0,
    );
    assert_eq!(mgr.cancel_all(), 1);
    assert!(sched.tasks.lock().unwrap().is_empty());

    // 重新手动添加自定义时间任务（精确 3600 秒后，0 Jitter）
    let target_ts = t0 + 3600.0;
    let (created, note) = mgr
        .create_manual_resume(
            ManualResumeDraft {
                client: ResumeClientKind::Codex,
                scheduled_at: target_ts,
                session_title: "Refactor Parser Module V4".into(),
                project_name: Some("DemoRepo".into()),
                cwd: None,
                session_id: None,
                message_fingerprints: Vec::new(),
                window_title: None,
                app_path: None,
                manual_binding_confirmed: true,
            },
            &cfg,
            t0,
        )
        .unwrap();
    assert_eq!(created.next_attempt_at, target_ts);
    assert_eq!(created.jitter_delay_secs, Some(0));
    assert_eq!(created.reset_time_source, ResetTimeSource::UserScheduled);
    assert!(created.scheduler_task_name.is_some());
    assert!(note.body.contains("WakeToRun") || note.body.contains("定时唤醒计划任务"));
    assert_eq!(sched.tasks.lock().unwrap().len(), 1);
    assert_eq!(sched.tasks.lock().unwrap()[0].1, target_ts);

    // 模拟重启后重载仍保留该手动定时任务
    let mut reloaded = ResumeManager::new(
        dir.join("pending_resumes.json"),
        PathBuf::from(r"C:\AgentAwake\agent-awake.exe"),
        sched,
        uia,
        Arc::new(AlwaysReadyQuotaChecker),
    );
    reloaded.isolate_mutex = true;
    reloaded.disable_live_metadata_enrich = true;
    assert_eq!(reloaded.records().len(), 2);
    let restored = reloaded
        .records()
        .iter()
        .find(|r| r.id == created.id)
        .unwrap();
    assert_eq!(restored.status, ResumeStatus::WaitingReset);
    assert_eq!(restored.next_attempt_at, target_ts);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn v024_t03_manual_codex_task_fires_at_exact_time_and_resumes() {
    let t0 = 1_800_000_000.0;
    let (clock, mut reg, _sched, uia, mut mgr, dir) = new_env(t0);
    let title = "Refactor Parser Module V4";
    *uia.codex_windows.lock().unwrap() = vec![codex_window(0x5050C, title)];
    let cfg = reg.config.clone();

    let target_ts = t0 + 600.0;
    let (created, _) = mgr
        .create_manual_resume(
            ManualResumeDraft {
                client: ResumeClientKind::Codex,
                scheduled_at: target_ts,
                session_title: title.into(),
                project_name: Some("DemoRepo".into()),
                cwd: None,
                session_id: None,
                message_fingerprints: Vec::new(),
                window_title: None,
                app_path: None,
                manual_binding_confirmed: true,
            },
            &cfg,
            t0,
        )
        .unwrap();

    // 到点前绝不触发
    *clock.lock().unwrap() = target_ts - 10.0;
    mgr.process_due(target_ts - 10.0, &cfg, &mut reg);
    assert_eq!(uia.send_action_count(), 0);
    assert_eq!(
        mgr.records()
            .iter()
            .find(|r| r.id == created.id)
            .unwrap()
            .status,
        ResumeStatus::WaitingReset
    );

    // 到达精确启动时间 -> 提交「继续」 -> 验证进入 Running
    *clock.lock().unwrap() = target_ts;
    mgr.process_due(target_ts, &cfg, &mut reg);
    assert_eq!(
        mgr.records()
            .iter()
            .find(|r| r.id == created.id)
            .unwrap()
            .status,
        ResumeStatus::VerifyingGeneration
    );
    assert_eq!(
        uia.recorded_actions(),
        vec![MockUiaAction::SubmitInput {
            hwnd: 0x5050C,
            node_id: "0.m.inp".into(),
            text: "继续".into(),
        }]
    );

    // 将模拟的停止按钮更新到真实主会话区（x > 819）以验证生成态确认
    let mut gen_win = codex_window(0x5050C, title);
    gen_win.nodes.push(mk_node(
        "0.m.stop",
        4,
        UiaControlType::Button,
        "Stop generating",
        "",
        "",
        "button",
        UiaRect {
            left: 1840,
            top: 1320,
            right: 1895,
            bottom: 1360,
        },
        None,
        true,
    ));
    *uia.codex_windows.lock().unwrap() = vec![gen_win];

    *clock.lock().unwrap() = target_ts + 6.0;
    mgr.process_due(target_ts + 6.0, &cfg, &mut reg);
    assert_eq!(
        mgr.records()
            .iter()
            .find(|r| r.id == created.id)
            .unwrap()
            .status,
        ResumeStatus::Running
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn v024_t04_manual_antigravity_task_sends_continue_via_combobox() {
    let t0 = 1_800_000_000.0;
    let (clock, mut reg, _sched, uia, mut mgr, dir) = new_env(t0);
    let title = "Nightly Doc Build";
    let project = "PC";
    *uia.agy_windows.lock().unwrap() = vec![agy_window(0x200948, title, project, false)];
    *uia.auto_transition_to_generating.lock().unwrap() = false;
    let cfg = reg.config.clone();

    let target_ts = t0 + 300.0;
    let (created, _) = mgr
        .create_manual_resume(
            ManualResumeDraft {
                client: ResumeClientKind::AntigravityDesktop,
                scheduled_at: target_ts,
                session_title: title.into(),
                project_name: Some(project.into()),
                cwd: None,
                session_id: None,
                message_fingerprints: Vec::new(),
                window_title: None,
                app_path: None,
                manual_binding_confirmed: true,
            },
            &cfg,
            t0,
        )
        .unwrap();

    *clock.lock().unwrap() = target_ts;
    mgr.process_due(target_ts, &cfg, &mut reg);
    assert_eq!(
        mgr.records()
            .iter()
            .find(|r| r.id == created.id)
            .unwrap()
            .status,
        ResumeStatus::VerifyingGeneration
    );
    assert_eq!(
        uia.recorded_actions(),
        vec![MockUiaAction::SubmitInput {
            hwnd: 0x200948,
            node_id: "0.m.inp".into(),
            text: "继续".into(),
        }]
    );

    *uia.agy_windows.lock().unwrap() = vec![agy_window(0x200948, title, project, true)];
    *clock.lock().unwrap() = target_ts + 6.0;
    mgr.process_due(target_ts + 6.0, &cfg, &mut reg);
    assert_eq!(
        mgr.records()
            .iter()
            .find(|r| r.id == created.id)
            .unwrap()
            .status,
        ResumeStatus::Running
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn v024_t05_manual_schedule_allows_48h_while_auto_quota_stays_capped_at_24h() {
    let t0 = 1_800_000_000.0;
    let (_clock, reg, sched, _uia, mut mgr, dir) = new_env(t0);
    let cfg = reg.config.clone(); // 默认 max_auto_wake_horizon_secs = 86400 (24h)

    // 自动额度事件为 48 小时后 -> 不得创建 WakeToRun 任务
    mgr.enqueue_quota_event(
        QuotaInterruptionEvent {
            client: ResumeClientKind::Codex,
            execution_mode: CodexExecutionMode::DesktopUia,
            session_id: "auto-weekly".into(),
            task_id: "task-auto-weekly".into(),
            cwd: r"C:\Work\Demo".into(),
            interrupted_at: t0,
            reason: "weekly usage limit".into(),
            quota_reset_at: Some(t0 + 48.0 * 3600.0),
            reset_time_source: ResetTimeSource::RateLimitTimestamp,
            quota_window_kind: QuotaWindowKind::Weekly,
            minimal_context: "Weekly Task".into(),
            model: None,
        },
        &cfg,
        t0,
    );
    assert!(mgr.records()[0].scheduler_task_name.is_none());
    assert_eq!(sched.tasks.lock().unwrap().len(), 0);

    // 用户手动定时 48 小时后 -> 允许创建 WakeToRun 计划任务
    let (manual, _) = mgr
        .create_manual_resume(
            ManualResumeDraft {
                client: ResumeClientKind::Codex,
                scheduled_at: t0 + 48.0 * 3600.0,
                session_title: "Weekend Batch Task".into(),
                project_name: None,
                cwd: None,
                session_id: None,
                message_fingerprints: Vec::new(),
                window_title: None,
                app_path: None,
                manual_binding_confirmed: true,
            },
            &cfg,
            t0,
        )
        .unwrap();
    assert!(manual.scheduler_task_name.is_some());
    assert_eq!(sched.tasks.lock().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}
