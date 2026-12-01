//! 原生 Windows UI Automation (UIA) 入口：独立 COM 工作线程调度、真实后端、只读审计报告与测试 Mock。

pub mod adapters;
#[cfg(windows)]
pub mod com;
pub mod session;
pub mod types;

pub use adapters::{
    adapter_for, execute_uia_resume_action, verify_generation_started, AntigravityUiaAdapter,
    CodexUiaAdapter, UiaAppAdapter, DEFAULT_UIA_CONTINUE_TEXT,
};
pub use types::{
    AppUiaAuditReport, FullUiaAuditReport, SessionLockState, TargetMatchOutcome, TargetSessionSpec,
    UiSessionInspection, UiaActionResult, UiaBackend, UiaControlType, UiaNodeInfo,
    UiaWindowSnapshot, WindowAuditSummary,
};

use crate::config::{log_dir, log_info};
use crate::models::{format_local_time, now, ResumeClientKind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// 在独立的 COM MTA 工作线程上执行 UIA 闭包，绝不阻塞 Win32 UI 消息循环。
pub fn run_on_uia_thread<T, F>(task_name: &str, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let name = format!("agent-awake-uia-{task_name}");
    let handle = std::thread::Builder::new()
        .name(name)
        .spawn(f)
        .map_err(|e| format!("创建 UIA 工作线程失败: {e}"))?;
    handle
        .join()
        .map_err(|_| "UIA 工作线程异常中止".to_string())?
}

/// 真实 Windows 原生 COM UIA 后端（所有 COM 调用自动在独立 MTA 工作线程上执行）。
#[derive(Default)]
pub struct WindowsUiaBackend;

impl UiaBackend for WindowsUiaBackend {
    fn check_session_unlocked(&self) -> SessionLockState {
        session::check_session_unlocked_windows()
    }

    fn inspect_app_windows(
        &self,
        client: ResumeClientKind,
    ) -> Result<Vec<UiaWindowSnapshot>, String> {
        #[cfg(windows)]
        {
            run_on_uia_thread("inspect", move || {
                let com = com::ComUiaSession::init()?;
                let adapter = adapter_for(client);
                com.enumerate_windows(
                    |exe, proc_name, title| adapter.matches_process(exe, proc_name, title),
                    24,
                    900,
                )
            })
        }
        #[cfg(not(windows))]
        {
            let _ = client;
            Ok(Vec::new())
        }
    }

    fn ensure_window_accessible(&self, hwnd: isize) -> Result<(), String> {
        #[cfg(windows)]
        {
            run_on_uia_thread("window", move || {
                let com = com::ComUiaSession::init()?;
                com.ensure_window_accessible(hwnd)
            })
        }
        #[cfg(not(windows))]
        {
            let _ = hwnd;
            Ok(())
        }
    }

    fn invoke_button(&self, hwnd: isize, node: &UiaNodeInfo) -> Result<String, String> {
        #[cfg(windows)]
        {
            let node_owned = node.clone();
            run_on_uia_thread("invoke", move || {
                let com = com::ComUiaSession::init()?;
                com.invoke_node(hwnd, &node_owned)
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (hwnd, node);
            Err("非 Windows 平台不支持原生 UIA".to_string())
        }
    }

    fn submit_input_text(
        &self,
        hwnd: isize,
        input_node: &UiaNodeInfo,
        text: &str,
    ) -> Result<String, String> {
        #[cfg(windows)]
        {
            let node_owned = input_node.clone();
            let text_owned = text.to_string();
            run_on_uia_thread("input", move || {
                let com = com::ComUiaSession::init()?;
                com.submit_input_node(hwnd, &node_owned, &text_owned)
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (hwnd, input_node, text);
            Err("非 Windows 平台不支持原生 UIA".to_string())
        }
    }
}

/// 执行完整的只读 UIA 控件树审计（Codex Desktop + Google Antigravity），并输出报告文件。
pub fn run_full_uia_audit(backend: &dyn UiaBackend) -> FullUiaAuditReport {
    let lock_state = backend.check_session_unlocked();
    let codex_windows = backend
        .inspect_app_windows(ResumeClientKind::Codex)
        .unwrap_or_default();
    let agy_windows = backend
        .inspect_app_windows(ResumeClientKind::AntigravityDesktop)
        .unwrap_or_default();

    let codex = CodexUiaAdapter.audit_windows(&codex_windows);
    let antigravity = AntigravityUiaAdapter.audit_windows(&agy_windows);

    FullUiaAuditReport {
        audited_at: format_local_time(now()),
        desktop_session_state: lock_state,
        codex,
        antigravity,
    }
}

/// 执行只读审计并将诊断报告写入 `%LOCALAPPDATA%\AgentAwake\logs\uia-audit-report.txt`。
pub fn write_uia_audit_report(
    backend: &dyn UiaBackend,
) -> Result<(FullUiaAuditReport, PathBuf), String> {
    let report = run_full_uia_audit(backend);
    let dir = log_dir();
    let _ = std::fs::create_dir_all(&dir);
    let out_path = dir.join("uia-audit-report.txt");
    let text = format_uia_audit_report(&report);
    std::fs::write(&out_path, text.as_bytes())
        .map_err(|e| format!("写入 UIA 审计报告失败: {e}"))?;
    log_info(
        "uia",
        &format!(
            "已完成 UIA 控件树只读审计: Codex窗口={} (exposed={}), Antigravity窗口={} (exposed={}), 报告={}",
            report.codex.windows_found,
            report.codex.accessibility_exposed,
            report.antigravity.windows_found,
            report.antigravity.accessibility_exposed,
            out_path.display()
        ),
    );
    Ok((report, out_path))
}

pub fn format_uia_audit_report(report: &FullUiaAuditReport) -> String {
    let mut s = String::new();
    s.push_str("Agent Awake — Windows 原生 UIA 控件树只读诊断报告\n");
    s.push_str("======================================================\n");
    s.push_str(&format!("审计时间：{}\n", report.audited_at));
    s.push_str(&format!(
        "桌面会话状态：{:?}\n\n",
        report.desktop_session_state
    ));

    for app in [&report.codex, &report.antigravity] {
        s.push_str(&format!("## {}\n", app.app_name));
        s.push_str(&format!(
            "发现窗口数：{} | Accessibility Tree 可访问：{}\n",
            app.windows_found,
            if app.accessibility_exposed {
                "是"
            } else {
                "否"
            }
        ));
        for note in &app.notes {
            s.push_str(&format!("说明：{note}\n"));
        }
        for w in &app.windows {
            s.push_str(&format!(
                "  - PID={} Proc={} HWND={} Class=`{}` Title=`{}`\n",
                w.pid, w.process_name, w.hwnd_hex, w.class_name, w.window_title
            ));
            s.push_str(&format!("    路径：{}\n", w.executable_path));
            s.push_str(&format!(
                "    节点数：{} | 树暴露：{} | 生成中：{}\n",
                w.node_count, w.accessibility_tree_exposed, w.is_generating
            ));
            s.push_str(&format!(
                "    继续/重试按钮：{:?}\n",
                w.detected_continue_buttons
            ));
            s.push_str(&format!(
                "    停止生成按钮：{:?}\n",
                w.detected_stop_buttons
            ));
            s.push_str(&format!("    输入框：{:?}\n", w.detected_inputs));
            s.push_str(&format!(
                "    额度限制提示：{:?}\n",
                w.detected_quota_notices
            ));
        }
        s.push('\n');
    }
    s
}

// =============================================================================
// 可控 Mock UIA 后端（专供 10 项 UIA 场景自动化测试使用，零真实副作用）
// =============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MockUiaAction {
    InvokeButton {
        hwnd: isize,
        button_name: String,
    },
    SubmitInput {
        hwnd: isize,
        node_id: String,
        text: String,
    },
}

#[derive(Clone)]
pub struct MockUiaBackend {
    pub lock_state: Arc<Mutex<SessionLockState>>,
    pub codex_windows: Arc<Mutex<Vec<UiaWindowSnapshot>>>,
    pub agy_windows: Arc<Mutex<Vec<UiaWindowSnapshot>>>,
    pub actions: Arc<Mutex<Vec<MockUiaAction>>>,
    /// 可选：当触发 Invoke/Submit 后自动切换为“正在生成中”模拟状态（用于验证 VERIFY_GENERATION -> RUNNING）
    pub auto_transition_to_generating: Arc<Mutex<bool>>,
    /// 可选：模拟底层 UIA 读取失败
    pub fail_inspect: Arc<Mutex<Option<String>>>,
}

impl Default for MockUiaBackend {
    fn default() -> Self {
        Self {
            lock_state: Arc::new(Mutex::new(SessionLockState::Unlocked {
                desktop_name: "Default".to_string(),
            })),
            codex_windows: Arc::new(Mutex::new(Vec::new())),
            agy_windows: Arc::new(Mutex::new(Vec::new())),
            actions: Arc::new(Mutex::new(Vec::new())),
            auto_transition_to_generating: Arc::new(Mutex::new(true)),
            fail_inspect: Arc::new(Mutex::new(None)),
        }
    }
}

impl MockUiaBackend {
    pub fn action_count(&self) -> usize {
        self.actions.lock().unwrap().len()
    }

    pub fn recorded_actions(&self) -> Vec<MockUiaAction> {
        self.actions.lock().unwrap().clone()
    }

    fn mark_window_generating(&self, hwnd: isize) {
        if !*self.auto_transition_to_generating.lock().unwrap() {
            return;
        }
        for store in [&self.codex_windows, &self.agy_windows] {
            let mut list = store.lock().unwrap();
            for w in list.iter_mut() {
                if w.hwnd == hwnd {
                    // 移除 Continue 按钮并加入 Stop generating 按钮模拟已进入生成态
                    w.nodes.retain(|n| {
                        !n.name.eq_ignore_ascii_case("Continue")
                            && n.name != "继续"
                            && !n.name.eq_ignore_ascii_case("Retry")
                    });
                    w.nodes.push(UiaNodeInfo {
                        node_id: "0.99".to_string(),
                        depth: 3,
                        control_type: UiaControlType::Button,
                        name: "Stop generating".to_string(),
                        automation_id: String::new(),
                        class_name: String::new(),
                        aria_role: "button".to_string(),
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
            }
        }
    }
}

impl UiaBackend for MockUiaBackend {
    fn check_session_unlocked(&self) -> SessionLockState {
        self.lock_state.lock().unwrap().clone()
    }

    fn inspect_app_windows(
        &self,
        client: ResumeClientKind,
    ) -> Result<Vec<UiaWindowSnapshot>, String> {
        if let Some(err) = self.fail_inspect.lock().unwrap().clone() {
            return Err(err);
        }
        let store = match client {
            ResumeClientKind::Codex => &self.codex_windows,
            ResumeClientKind::AntigravityDesktop | ResumeClientKind::AntigravityCli => {
                &self.agy_windows
            }
        };
        Ok(store.lock().unwrap().clone())
    }

    fn ensure_window_accessible(&self, _hwnd: isize) -> Result<(), String> {
        Ok(())
    }

    fn invoke_button(&self, hwnd: isize, node: &UiaNodeInfo) -> Result<String, String> {
        self.actions
            .lock()
            .unwrap()
            .push(MockUiaAction::InvokeButton {
                hwnd,
                button_name: node.name.clone(),
            });
        self.mark_window_generating(hwnd);
        Ok("MockInvokePattern::Invoke".to_string())
    }

    fn submit_input_text(
        &self,
        hwnd: isize,
        input_node: &UiaNodeInfo,
        text: &str,
    ) -> Result<String, String> {
        self.actions
            .lock()
            .unwrap()
            .push(MockUiaAction::SubmitInput {
                hwnd,
                node_id: input_node.node_id.clone(),
                text: text.to_string(),
            });
        self.mark_window_generating(hwnd);
        Ok("MockValuePattern::SetValue + Enter".to_string())
    }
}
