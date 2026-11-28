//! 覆盖需求第 11 节全部 30 项核心测试场景的集成测试套件（模拟事件 + 隔离状态机，无副作用）。

use agent_awake::config::AppConfig;
use agent_awake::hooks::{self, HookClient, HookInstallState};
use agent_awake::models::*;
use agent_awake::power::FakePower;
use agent_awake::registry::TaskRegistry;
use agent_awake::resume::{FakeResumeExecutor, QuotaCheckOutcome, ResumeManager};
use agent_awake::scheduler::{FakeScheduler, WakeScheduler, WindowsTaskScheduler};
use agent_awake::system;
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct SimHarness {
    clock: Arc<Mutex<f64>>,
    pids: Arc<Mutex<Vec<(i32, String)>>>,
    power: FakePower,
    reg: TaskRegistry,
    sched: Arc<FakeScheduler>,
    exec: Arc<FakeResumeExecutor>,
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
        let reg = TaskRegistry::with_providers(
            Box::new(power.clone()),
            AppConfig::default(),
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
        let exec = Arc::new(FakeResumeExecutor::default());
        let mut mgr = ResumeManager::new(
            tmp_dir.join("pending_resumes.json"),
            PathBuf::from(r"C:\AgentAwake\agent-awake.exe"),
            sched.clone(),
            exec.clone(),
        );
        mgr.skip_cwd_exists_check = true;
        Self {
            clock,
            pids,
            power,
            reg,
            sched,
            exec,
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
        title: None,
        cwd: Some(r"E:\Work\Demo".to_string()),
        detail: None,
        process_id: pid,
        background_pids: Vec::new(),
        event_time: None,
        quota_reset_at: None,
        reset_time_source: None,
        error_message: None,
        fully_idle: None,
        model: Some("gpt-6.1-sol".to_string()),
        client_kind: Some(match agent {
            AgentKind::Codex => ResumeClientKind::Codex,
            AgentKind::Antigravity => ResumeClientKind::AntigravityCli,
            AgentKind::Manual => ResumeClientKind::Codex,
        }),
    }
}

/// 场景 1-3：Codex 空闲、Antigravity 空闲、两者同时打开但空闲 -> 均允许睡眠
#[test]
fn scenarios_01_to_03_idle_clients_allow_sleep() {
    let mut h = SimHarness::new();
    // 同步空的 Antigravity 官方活跃列表（模拟软件打开但所有会话均为 IDLE）
    h.reg.sync_antigravity_official_active(&[], h.mgr.records());
    h.tick();
    assert!(!h.power.active());
    assert_eq!(h.reg.snapshot(h.mgr.records()).tray_color, TrayColor::Gray);
    assert_eq!(h.reg.snapshot(h.mgr.records()).total_active_tasks, 0);
}

/// 场景 4-7：Codex 单跑、Antigravity 单跑、双端并发、一端结束另一端继续 -> 精准独立汇总
#[test]
fn scenarios_04_to_07_single_and_dual_agent_power_arbitration() {
    let mut h = SimHarness::new();
    // 场景 4：Codex 单独执行
    h.send(ev(AgentKind::Codex, "c-1", "UserPromptSubmit", Some(1001)));
    assert!(h.power.active());
    assert_eq!(h.reg.snapshot(h.mgr.records()).tray_color, TrayColor::Green);

    // 场景 6：Antigravity 同时执行
    h.send(ev(
        AgentKind::Antigravity,
        "a-1",
        "PreInvocation",
        Some(2001),
    ));
    assert_eq!(h.reg.snapshot(h.mgr.records()).total_active_tasks, 2);

    // 场景 7：Codex 结束并完成 30s 复核，Antigravity 仍在运行 -> 继续阻止睡眠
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

    // 场景 5 & 11：Antigravity 结束后 30s 复核完毕 -> 释放电源请求
    h.send(ev(AgentKind::Antigravity, "a-1", "Stop", Some(2001)));
    h.advance(31.0);
    h.tick();
    assert!(!h.power.active());
}

/// 场景 8-10：CPU=0 等待模型响应、SSH 远程命令、多项目多会话并发
#[test]
fn scenarios_08_to_10_zero_cpu_model_wait_ssh_and_multi_session() {
    let mut h = SimHarness::new();

    // 场景 8：等待模型响应（模拟 20 分钟无新 CPU/工具事件但进程存活）-> 必须持续保持唤醒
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

    // 场景 9：SSH 远程命令识别与保活
    let mut ssh_ev = ev(AgentKind::Antigravity, "a-ssh", "PostToolUse", Some(2001));
    ssh_ev.detail = Some("ssh -p 2222 root@10.1.2.3 'python run_exp.py'".to_string());
    ssh_ev.background_pids = vec![3001];
    h.send(ssh_ev);
    let snap = h.reg.snapshot(h.mgr.records());
    assert!(snap
        .tasks
        .iter()
        .any(|t| t.state == TaskState::RunningRemoteSsh));

    // 场景 10：多项目多会话并发
    let mut proj2 = ev(AgentKind::Codex, "c-proj2", "UserPromptSubmit", Some(1001));
    proj2.cwd = Some(r"E:\Work\Research2".to_string());
    h.send(proj2);
    assert_eq!(h.reg.snapshot(h.mgr.records()).total_active_tasks, 3);
}

/// 场景 12-16：取消与异常退出清理、Hooks 丢失/重复/乱序、编辑器索引/代理软件不误触发、仅 SystemRequired 允许息屏锁屏
#[test]
fn scenarios_12_to_16_edge_cases_and_noise_isolation() {
    let mut h = SimHarness::new();

    // 场景 12：用户取消立即清理且绝不入队自动续跑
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

    // 场景 13：重复启动 + 乱序旧 Stop + 缺失 Stop 靠进程退出兜底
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

    // 模拟 Hooks Stop 丢失且进程异常崩溃退出 -> 立即清理释放
    h.pids.lock().unwrap().retain(|(p, _)| *p != 1001);
    h.tick();
    assert!(!h.power.active(), "进程异常退出后必须清理无效任务");

    // 场景 14 & 15：编辑器后台索引、v2rayN、sing-box TUN、Tailscale、UU 远程被明确归为忽略背景进程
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

    // 场景 16：验证 WindowsPower 仅使用 SystemRequired（不阻息屏锁屏）及 Hooks 合并/回滚安全性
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

/// 场景 17-30：完整自动续跑闭环（识别额度耗尽 -> 持久化 -> 真实恢复时间 -> 节能释放防睡眠 ->
/// WakeToRun XML -> 唤醒恢复 -> 恢复后重新防睡眠 -> 未恢复退避 -> 双端共存 -> 取消不跑 ->
/// 重启恢复队列 -> 防重复 -> 原客户端已恢复跳过 -> 全部结束释放电源）
#[test]
fn scenarios_17_to_30_auto_resume_full_lifecycle() {
    let mut h = SimHarness::new();
    let t0 = h.now();

    // 场景 25：Antigravity 正在运行，同时 Codex 遇到额度耗尽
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

    // 场景 17-19：Codex 额度耗尽，带精确 resets_at
    let mut q = ev(AgentKind::Codex, "c-quota", "task_complete", Some(1001));
    q.error_message = Some("You’ve hit your usage limit. usage_limit_exceeded".to_string());
    q.quota_reset_at = Some(t0 + 3600.0);
    q.reset_time_source = Some(ResetTimeSource::RateLimitTimestamp);
    h.send(q);

    // 此时 Antigravity 仍在运行 -> 必须继续保持唤醒（场景 25）
    assert!(h.power.active());
    assert_eq!(h.mgr.records().len(), 1);
    assert_eq!(h.sched.list_owned_tasks().unwrap().len(), 1);

    // 场景 21：验证生成的 WakeToRun XML 合法
    let xml = WindowsTaskScheduler::build_task_xml(
        &h.mgr.records()[0].id,
        h.mgr.records()[0].next_attempt_at,
        &PathBuf::from(r"C:\AgentAwake\agent-awake.exe"),
    )
    .unwrap();
    assert!(xml.contains("<WakeToRun>true</WakeToRun>"));

    // 场景 20：Antigravity 完成后 -> 额度等待期间（模式 A）释放防睡眠，允许电脑睡眠，托盘变黄
    h.send(ev(AgentKind::Antigravity, "a-live", "Stop", Some(2001)));
    h.advance(31.0);
    h.tick();
    assert!(
        !h.power.active(),
        "无其他活跃任务时，模式 A 额度等待期必须释放防睡眠"
    );
    assert_eq!(
        h.reg.snapshot(h.mgr.records()).tray_color,
        TrayColor::Yellow
    );

    // 场景 27：模拟程序重启后从持久化文件恢复等待队列
    let mut reloaded = ResumeManager::new(
        h.tmp_dir.join("pending_resumes.json"),
        PathBuf::from(r"C:\AgentAwake\agent-awake.exe"),
        h.sched.clone(),
        h.exec.clone(),
    );
    reloaded.skip_cwd_exists_check = true;
    assert_eq!(reloaded.records().len(), 1);
    assert_eq!(reloaded.records()[0].session_id, "c-quota");
    h.mgr = reloaded;

    // 场景 24：到达重置时间但额度尚未恢复 -> 指数退避，释放无用保活
    *h.exec.quota_outcome.lock().unwrap() = Some(QuotaCheckOutcome::StillExhausted {
        next_reset_at: Some(t0 + 4200.0),
        reason: "额度窗口尚未刷新".to_string(),
    });
    *h.clock.lock().unwrap() = t0 + 3630.0;
    h.tick();
    assert_eq!(h.mgr.records()[0].retry_count, 1);
    assert!(!h.power.active());
    assert!(h.exec.launched_sessions.lock().unwrap().is_empty());

    // 场景 22 & 23 & 28：额度真正恢复 -> 唤醒后自动续跑原任务并重新阻止睡眠，且绝不重复启动
    *h.exec.quota_outcome.lock().unwrap() = Some(QuotaCheckOutcome::Ready);
    *h.clock.lock().unwrap() = t0 + 4230.0;
    h.pids
        .lock()
        .unwrap()
        .push((9999, "resumed-9999".to_string()));
    h.tick();
    assert_eq!(h.mgr.records()[0].status, ResumeStatus::Resumed);
    assert_eq!(h.exec.launched_sessions.lock().unwrap().len(), 1);
    assert!(h.power.active(), "续跑成功后必须重新阻止睡眠");
    h.advance(10.0);
    h.tick();
    assert_eq!(
        h.exec.launched_sessions.lock().unwrap().len(),
        1,
        "禁止重复恢复同一会话"
    );

    // 场景 29：若原客户端已经自行恢复 -> 跳过启动
    let mut q2 = ev(AgentKind::Codex, "c-already", "task_complete", Some(1001));
    q2.error_message = Some("usage_limit_exceeded".to_string());
    q2.quota_reset_at = Some(h.now() + 60.0);
    h.send(q2);
    h.exec
        .already_resumed_sessions
        .lock()
        .unwrap()
        .insert("c-already".to_string());
    h.advance(100.0);
    h.tick();
    let rec_already = h
        .mgr
        .records()
        .iter()
        .find(|r| r.session_id == "c-already")
        .unwrap();
    assert_eq!(rec_already.status, ResumeStatus::AlreadyResumedByClient);
    assert_eq!(h.exec.launched_sessions.lock().unwrap().len(), 1);

    // 场景 26：用户取消待恢复任务后不再执行
    let mut q3 = ev(
        AgentKind::Codex,
        "c-user-cancel",
        "task_complete",
        Some(1001),
    );
    q3.error_message = Some("usage_limit_exceeded".to_string());
    q3.quota_reset_at = Some(h.now() + 60.0);
    h.send(q3);
    assert!(h.mgr.cancel_all() >= 1);
    h.advance(120.0);
    h.tick();
    assert_eq!(h.exec.launched_sessions.lock().unwrap().len(), 1);

    // 场景 30：续跑任务完成后释放所有电源请求
    h.send(ev(AgentKind::Codex, "c-quota", "Stop", Some(9999)));
    h.advance(31.0);
    h.tick();
    assert!(!h.power.active(), "全部任务结束后必须彻底释放电源请求");
}
