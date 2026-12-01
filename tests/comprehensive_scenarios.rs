//! 核心集成测试套件：防睡眠状态机、双 Agent 独立仲裁、噪声隔离、Hooks 安全合并与 UIA 自动续跑生命周期。

use agent_awake::config::AppConfig;
use agent_awake::hooks::{self, HookClient, HookInstallState};
use agent_awake::models::*;
use agent_awake::power::FakePower;
use agent_awake::registry::TaskRegistry;
use agent_awake::resume::{QuotaCheckOutcome, QuotaChecker, ResumeManager};
use agent_awake::scheduler::{FakeScheduler, WakeScheduler, WindowsTaskScheduler};
use agent_awake::system;
use agent_awake::uia::{MockUiaBackend, UiaControlType, UiaNodeInfo, UiaWindowSnapshot};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct MockQuotaChecker {
    outcome: Arc<Mutex<QuotaCheckOutcome>>,
}

impl MockQuotaChecker {
    fn ready() -> Self {
        Self {
            outcome: Arc::new(Mutex::new(QuotaCheckOutcome::Ready)),
        }
    }
}

impl QuotaChecker for MockQuotaChecker {
    fn check_quota(
        &self,
        _rec: &PendingResume,
        _config: &AppConfig,
        _now_ts: f64,
    ) -> QuotaCheckOutcome {
        self.outcome.lock().unwrap().clone()
    }
}

struct SimHarness {
    clock: Arc<Mutex<f64>>,
    pids: Arc<Mutex<Vec<(i32, String)>>>,
    power: FakePower,
    reg: TaskRegistry,
    sched: Arc<FakeScheduler>,
    uia: Arc<MockUiaBackend>,
    quota: Arc<MockQuotaChecker>,
    mgr: ResumeManager,
    tmp_dir: PathBuf,
}

impl SimHarness {
    fn new() -> Self {
        let tmp_dir = std::env::temp_dir().join(format!("agent-awake-sim-{}", new_id()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let clock = Arc::new(Mutex::new(1_800_000_000.0));
        let pids = Arc::new(Mutex::new(vec![
            (1001, "codex-1001".to_string()),
            (2001, "agy-2001".to_string()),
            (3001, "ssh-bg-3001".to_string()),
        ]));
        let power = FakePower::default();
        let c = clock.clone();
        let p = pids.clone();
        let cfg = AppConfig {
            quota_jitter_min_secs: 120,
            quota_jitter_max_secs: 120,
            ..Default::default()
        };
        let reg = TaskRegistry::with_providers(
            Box::new(power.clone()),
            cfg,
            Box::new(move || *c.lock().unwrap()),
            Box::new(move |pid| {
                p.lock()
                    .unwrap()
                    .iter()
                    .find(|(id, _)| *id == pid)
                    .map(|(_, fp)| fp.clone())
            }),
        );
        let sched = Arc::new(FakeScheduler::default());
        let uia = Arc::new(MockUiaBackend::default());
        let quota = Arc::new(MockQuotaChecker::ready());
        let mut mgr = ResumeManager::new(
            tmp_dir.join("pending_resumes.json"),
            PathBuf::from(r"C:\AgentAwake\agent-awake.exe"),
            sched.clone(),
            uia.clone(),
            quota.clone(),
        );
        mgr.skip_cwd_exists_check = true;
        mgr.isolate_mutex = true;
        mgr.verify_min_wait_secs = 5.0;
        Self {
            clock,
            pids,
            power,
            reg,
            sched,
            uia,
            quota,
            mgr,
            tmp_dir,
        }
    }

    fn now(&self) -> f64 {
        *self.clock.lock().unwrap()
    }

    fn advance(&self, secs: f64) {
        *self.clock.lock().unwrap() += secs;
    }

    fn tick(&mut self) {
        let q = self.reg.drain_quota_events();
        let t = self.now();
        for ev in q {
            self.mgr.enqueue_quota_event(ev, &self.reg.config, t);
        }
        let cfg = self.reg.config.clone();
        self.mgr.process_due(t, &cfg, &mut self.reg);
        self.reg.tick(self.mgr.records());
    }

    fn send(&mut self, ev: AgentEventPayload) {
        self.reg.ingest_event(ev, self.mgr.records());
        let q = self.reg.drain_quota_events();
        let t = self.now();
        for qe in q {
            self.mgr.enqueue_quota_event(qe, &self.reg.config, t);
        }
        self.reg.reconcile_power(self.mgr.records());
    }
}

impl Drop for SimHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp_dir);
    }
}

fn ev(agent: AgentKind, sid: &str, name: &str, pid: Option<i32>) -> AgentEventPayload {
    AgentEventPayload {
        agent,
        session_id: sid.to_string(),
        event_name: name.to_string(),
        state: None,
        source: DetectionSource::ReliableHook,
        title: Some("Demo".to_string()),
        cwd: Some(r"E:\Work\Demo".to_string()),
        detail: None,
        process_id: pid,
        background_pids: Vec::new(),
        event_time: None,
        quota_reset_at: None,
        reset_time_source: None,
        quota_window_kind: None,
        error_message: None,
        fully_idle: None,
        model: Some("gpt-6.1-sol".to_string()),
        client_kind: Some(match agent {
            AgentKind::Codex => ResumeClientKind::Codex,
            AgentKind::Antigravity => ResumeClientKind::AntigravityDesktop,
            AgentKind::Manual => ResumeClientKind::Codex,
        }),
        execution_mode: Some(CodexExecutionMode::DesktopUia),
    }
}

fn mock_codex_window(title: &str, generating: bool) -> UiaWindowSnapshot {
    let mut nodes = vec![
        UiaNodeInfo {
            node_id: "0.1".into(),
            depth: 2,
            control_type: UiaControlType::Document,
            name: "Codex".into(),
            automation_id: String::new(),
            class_name: "Chrome_RenderWidgetHostHWND".into(),
            aria_role: "document".into(),
            value: None,
            is_enabled: true,
            is_offscreen: false,
            has_invoke: false,
            has_value: false,
            value_read_only: true,
            has_text: true,
            has_legacy: false,
        },
        UiaNodeInfo {
            node_id: "0.2".into(),
            depth: 3,
            control_type: UiaControlType::Text,
            name: format!("Session: {title}"),
            automation_id: String::new(),
            class_name: String::new(),
            aria_role: "heading".into(),
            value: None,
            is_enabled: true,
            is_offscreen: false,
            has_invoke: false,
            has_value: false,
            value_read_only: true,
            has_text: false,
            has_legacy: false,
        },
        UiaNodeInfo {
            node_id: "0.3".into(),
            depth: 3,
            control_type: UiaControlType::Edit,
            name: "Message Codex".into(),
            automation_id: String::new(),
            class_name: String::new(),
            aria_role: "textbox".into(),
            value: Some(String::new()),
            is_enabled: true,
            is_offscreen: false,
            has_invoke: false,
            has_value: true,
            value_read_only: false,
            has_text: true,
            has_legacy: true,
        },
    ];
    if generating {
        nodes.push(UiaNodeInfo {
            node_id: "0.4".into(),
            depth: 3,
            control_type: UiaControlType::Button,
            name: "Stop generating".into(),
            automation_id: String::new(),
            class_name: String::new(),
            aria_role: "button".into(),
            value: None,
            is_enabled: true,
            is_offscreen: false,
            has_invoke: true,
            has_value: false,
            value_read_only: true,
            has_text: false,
            has_legacy: true,
        });
    } else {
        nodes.push(UiaNodeInfo {
            node_id: "0.4".into(),
            depth: 3,
            control_type: UiaControlType::Button,
            name: "Continue".into(),
            automation_id: String::new(),
            class_name: String::new(),
            aria_role: "button".into(),
            value: None,
            is_enabled: true,
            is_offscreen: false,
            has_invoke: true,
            has_value: false,
            value_read_only: true,
            has_text: false,
            has_legacy: true,
        });
    }
    UiaWindowSnapshot {
        hwnd: 0x12345,
        process_id: 17984,
        process_name: "ChatGPT.exe".into(),
        executable_path: r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1120.6357.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe".into(),
        window_title: format!("Codex — {title}"),
        class_name: "Chrome_WidgetWin_1".into(),
        is_minimized: false,
        accessibility_tree_exposed: true,
        nodes,
    }
}

#[test]
fn scenarios_01_to_03_idle_clients_allow_sleep() {
    let mut h = SimHarness::new();
    h.reg.sync_antigravity_official_active(&[], h.mgr.records());
    h.tick();
    assert!(!h.power.active());
    assert_eq!(h.reg.snapshot(h.mgr.records()).tray_color, TrayColor::Gray);
    assert_eq!(h.reg.snapshot(h.mgr.records()).total_active_tasks, 0);
}

#[test]
fn scenarios_04_to_07_single_and_dual_agent_power_arbitration() {
    let mut h = SimHarness::new();
    h.send(ev(AgentKind::Codex, "c-1", "UserPromptSubmit", Some(1001)));
    assert!(h.power.active());
    assert_eq!(h.reg.snapshot(h.mgr.records()).tray_color, TrayColor::Green);

    h.send(ev(
        AgentKind::Antigravity,
        "a-1",
        "PreInvocation",
        Some(2001),
    ));
    assert_eq!(h.reg.snapshot(h.mgr.records()).total_active_tasks, 2);

    h.send(ev(AgentKind::Codex, "c-1", "Stop", Some(1001)));
    h.advance(35.0);
    h.tick();
    assert!(h.power.active());
    assert_eq!(h.reg.snapshot(h.mgr.records()).codex.active_task_count, 0);
    assert_eq!(
        h.reg
            .snapshot(h.mgr.records())
            .antigravity
            .active_task_count,
        1
    );

    h.send(ev(AgentKind::Antigravity, "a-1", "Stop", Some(2001)));
    h.advance(31.0);
    h.tick();
    assert!(!h.power.active());
}

#[test]
fn scenarios_08_to_10_zero_cpu_model_wait_ssh_and_multi_session() {
    let mut h = SimHarness::new();
    h.send(ev(
        AgentKind::Codex,
        "c-wait",
        "UserPromptSubmit",
        Some(1001),
    ));
    h.advance(1200.0);
    h.tick();
    assert!(
        h.power.active(),
        "等待模型响应 20 分钟且 CPU≈0 不得误判为空闲"
    );

    let mut ssh_ev = ev(AgentKind::Antigravity, "a-ssh", "PostToolUse", Some(2001));
    ssh_ev.detail = Some("ssh -p 2222 root@10.1.2.3 'python run_exp.py'".to_string());
    ssh_ev.background_pids = vec![3001];
    h.send(ssh_ev);
    let snap = h.reg.snapshot(h.mgr.records());
    assert!(snap
        .tasks
        .iter()
        .any(|t| t.state == TaskState::RunningRemoteSsh));

    let mut proj2 = ev(AgentKind::Codex, "c-proj2", "UserPromptSubmit", Some(1001));
    proj2.cwd = Some(r"E:\Work\Research2".to_string());
    h.send(proj2);
    assert_eq!(h.reg.snapshot(h.mgr.records()).total_active_tasks, 3);
}

#[test]
fn scenarios_12_to_16_edge_cases_and_noise_isolation() {
    let mut h = SimHarness::new();
    h.send(ev(
        AgentKind::Codex,
        "c-cancel",
        "UserPromptSubmit",
        Some(1001),
    ));
    h.send(ev(AgentKind::Codex, "c-cancel", "turn_aborted", Some(1001)));
    h.tick();
    assert!(!h.power.active());
    assert!(h.mgr.records().is_empty());

    let t0 = h.now();
    let mut s = ev(AgentKind::Codex, "c-dup", "UserPromptSubmit", Some(1001));
    s.event_time = Some(t0);
    h.send(s.clone());
    h.send(s);
    assert_eq!(h.reg.snapshot(h.mgr.records()).total_active_tasks, 1);

    h.advance(10.0);
    let mut tool = ev(AgentKind::Codex, "c-dup", "PreToolUse", Some(1001));
    tool.event_time = Some(t0 + 10.0);
    h.send(tool);
    let mut old_stop = ev(AgentKind::Codex, "c-dup", "Stop", Some(1001));
    old_stop.event_time = Some(t0 + 1.0);
    h.send(old_stop);
    assert!(h.power.active(), "旧时间戳乱序 Stop 必须忽略");

    h.pids.lock().unwrap().retain(|(p, _)| *p != 1001);
    h.tick();
    assert!(!h.power.active(), "进程异常退出后必须清理无效任务");

    for proc_name in [
        "v2rayN.exe",
        "sing-box.exe",
        "tailscaled.exe",
        "tailscale-ipn.exe",
        "language_server.exe",
        "rust-analyzer.exe",
        "uuremote.exe",
    ] {
        assert!(system::is_ignored_background_network_app(proc_name));
    }

    let hooks_file = h.tmp_dir.join("codex-hooks.json");
    std::fs::write(
        &hooks_file,
        json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "user-cmd"}]}]}})
            .to_string(),
    )
    .unwrap();
    hooks::install(
        "C:/AgentAwake/agent-awake.exe",
        HookClient::Codex,
        Some(&hooks_file),
    )
    .unwrap();
    assert_eq!(
        hooks::status(
            "C:/AgentAwake/agent-awake.exe",
            HookClient::Codex,
            Some(&hooks_file)
        ),
        HookInstallState::Installed
    );
    hooks::uninstall(HookClient::Codex, Some(&hooks_file)).unwrap();
    let content = std::fs::read_to_string(&hooks_file).unwrap();
    assert!(content.contains("user-cmd"));
}

#[test]
fn scenarios_17_to_30_uia_auto_resume_full_lifecycle() {
    let mut h = SimHarness::new();
    let t0 = h.now();

    *h.uia.codex_windows.lock().unwrap() = vec![mock_codex_window("Demo", false)];

    h.send(ev(
        AgentKind::Antigravity,
        "a-live",
        "PreInvocation",
        Some(2001),
    ));
    h.send(ev(
        AgentKind::Codex,
        "c-quota",
        "UserPromptSubmit",
        Some(1001),
    ));
    assert_eq!(h.reg.snapshot(h.mgr.records()).total_active_tasks, 2);

    let mut q = ev(AgentKind::Codex, "c-quota", "task_complete", Some(1001));
    q.error_message = Some("You’ve hit your usage limit. usage_limit_exceeded".to_string());
    q.quota_reset_at = Some(t0 + 3600.0);
    q.reset_time_source = Some(ResetTimeSource::RateLimitTimestamp);
    h.send(q);

    assert!(h.power.active());
    assert_eq!(h.mgr.records().len(), 1);
    assert_eq!(h.sched.list_owned_tasks().unwrap().len(), 1);

    let xml = WindowsTaskScheduler::build_task_xml(
        &h.mgr.records()[0].id,
        h.mgr.records()[0].next_attempt_at,
        &PathBuf::from(r"C:\AgentAwake\agent-awake.exe"),
    )
    .unwrap();
    assert!(xml.contains("<WakeToRun>true</WakeToRun>"));

    // Antigravity 完成后 -> 节能模式释放防睡眠，托盘变黄
    h.send(ev(AgentKind::Antigravity, "a-live", "Stop", Some(2001)));
    h.advance(31.0);
    h.tick();
    assert!(!h.power.active());
    assert_eq!(
        h.reg.snapshot(h.mgr.records()).tray_color,
        TrayColor::Yellow
    );

    // 模拟重启恢复队列
    let mut reloaded = ResumeManager::new(
        h.tmp_dir.join("pending_resumes.json"),
        PathBuf::from(r"C:\AgentAwake\agent-awake.exe"),
        h.sched.clone(),
        h.uia.clone(),
        h.quota.clone(),
    );
    reloaded.skip_cwd_exists_check = true;
    reloaded.isolate_mutex = true;
    assert_eq!(reloaded.records().len(), 1);
    h.mgr = reloaded;

    // 额度未恢复 -> 顺延并不触发 UIA 动作
    *h.quota.outcome.lock().unwrap() = QuotaCheckOutcome::StillExhausted {
        next_reset_at: Some(t0 + 4200.0),
        window_kind: QuotaWindowKind::FiveHour,
        reason: "额度窗口尚未刷新".to_string(),
    };
    *h.clock.lock().unwrap() = t0 + 3600.0 + 20.0 + 125.0;
    h.tick();
    assert_eq!(h.uia.action_count(), 0);
    assert!(!h.power.active());

    // 额度恢复 -> UIA 单次点击 Continue -> VERIFY_GENERATION -> 等待 6s -> RUNNING
    *h.quota.outcome.lock().unwrap() = QuotaCheckOutcome::Ready;
    *h.clock.lock().unwrap() = t0 + 4200.0 + 20.0 + 125.0;
    h.tick();
    assert_eq!(h.mgr.records()[0].status, ResumeStatus::VerifyGeneration);
    assert_eq!(h.uia.action_count(), 1);
    assert!(h.power.active(), "VERIFY_GENERATION 阶段保持唤醒");

    h.advance(6.0);
    h.tick();
    assert_eq!(h.mgr.records()[0].status, ResumeStatus::Running);
    assert_eq!(h.uia.action_count(), 1, "禁止重复点击");
    assert!(h.power.active(), "RUNNING 阶段保持唤醒");

    // 模拟界面生成结束 -> COMPLETED -> 释放电源与计划任务
    *h.uia.codex_windows.lock().unwrap() = vec![mock_codex_window("Demo", false)];
    h.advance(10.0);
    h.tick();
    assert_eq!(h.mgr.records()[0].status, ResumeStatus::Completed);
    assert!(!h.power.active());
}
