//! Codex Desktop 与 Google Antigravity 独立 UIA Adapter 实现。
//!
//! 设计原则：
//! - 严格分离 Codex 与 Antigravity 的进程识别、会话校验与控件定位逻辑，绝不混用；
//! - 不猜测未验证的 `AutomationId`，不依赖屏幕坐标盲点；
//! - 防止发错对话：必须同时校验进程身份、会话标题、任务标识/指纹以及唯一候选性；
//! - 宁可返回 `TargetUnverified` / `UiaUnsupported` / `ManualIntervention`，也绝不向错误会话发送任何内容。

use crate::models::ResumeClientKind;
use crate::uia::types::{
    AppUiaAuditReport, TargetMatchOutcome, TargetSessionSpec, UiSessionInspection, UiaActionResult,
    UiaBackend, UiaControlType, UiaNodeInfo, UiaWindowSnapshot, WindowAuditSummary,
};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// 默认输入框回退续跑文字。
pub const DEFAULT_UIA_CONTINUE_TEXT: &str = "继续";

const CONTINUE_BUTTON_LABELS: &[&str] = &[
    "continue",
    "continue generating",
    "retry",
    "try again",
    "resume",
    "继续",
    "继续生成",
    "重试",
    "重新尝试",
    "再次尝试",
];

const STOP_BUTTON_LABELS: &[&str] = &[
    "stop generating",
    "stop response",
    "stop",
    "cancel generation",
    "停止生成",
    "停止响应",
    "停止",
    "中止生成",
];

const SEND_BUTTON_LABELS: &[&str] = &["send", "send message", "submit", "发送", "提交"];

const QUOTA_NOTICE_KEYWORDS: &[&str] = &[
    "usage limit",
    "rate limit",
    "quota",
    "too many requests",
    "hit your limit",
    "try again",
    "额度",
    "配额",
    "限额",
    "达到限制",
    "次数已用完",
];

/// 单应用 UIA Adapter 抽象接口。
pub trait UiaAppAdapter: Send + Sync {
    fn app_name(&self) -> &'static str;
    fn matches_process(
        &self,
        executable_path: &str,
        process_name: &str,
        window_title: &str,
    ) -> bool;

    /// 从候选窗口列表中定位并多重校验唯一目标会话（防止发错对话）。
    fn verify_target_session(
        &self,
        windows: &[UiaWindowSnapshot],
        spec: &TargetSessionSpec,
    ) -> TargetMatchOutcome;

    /// 检查已验证目标窗口内的界面控件状态（生成中、额度提示、继续按钮、输入框、消息摘要）。
    fn inspect_ui_state(&self, window: &UiaWindowSnapshot) -> UiSessionInspection;

    /// 生成只读控件树审计摘要。
    fn audit_windows(&self, windows: &[UiaWindowSnapshot]) -> AppUiaAuditReport {
        let mut summaries = Vec::with_capacity(windows.len());
        let mut any_exposed = false;
        let mut notes = Vec::new();

        for w in windows {
            if w.accessibility_tree_exposed {
                any_exposed = true;
            }
            let insp = self.inspect_ui_state(w);
            let detected_buttons: Vec<String> = w
                .nodes
                .iter()
                .filter(|n| n.control_type == UiaControlType::Button && !n.name.trim().is_empty())
                .map(|n| n.name.trim().to_string())
                .take(25)
                .collect();
            let detected_continue_buttons: Vec<String> = w
                .nodes
                .iter()
                .filter(|n| is_continue_button_node(n))
                .map(|n| {
                    format!(
                        "{} (en={}, off={})",
                        n.name.trim(),
                        n.is_enabled,
                        n.is_offscreen
                    )
                })
                .collect();
            let detected_stop_buttons: Vec<String> = w
                .nodes
                .iter()
                .filter(|n| is_stop_button_node(n))
                .map(|n| {
                    format!(
                        "{} (en={}, off={})",
                        n.name.trim(),
                        n.is_enabled,
                        n.is_offscreen
                    )
                })
                .collect();
            let detected_inputs: Vec<String> = w
                .nodes
                .iter()
                .filter(|n| is_chat_input_node(n))
                .map(|n| {
                    format!(
                        "{} [type={}, role={}, val_pat={}, text_pat={}]",
                        if n.name.trim().is_empty() {
                            "<unnamed>"
                        } else {
                            n.name.trim()
                        },
                        n.control_type.label(),
                        n.aria_role,
                        n.has_value,
                        n.has_text
                    )
                })
                .collect();
            let detected_quota_notices: Vec<String> = w
                .nodes
                .iter()
                .filter(|n| {
                    contains_quota_notice(&n.name)
                        || n.value.as_deref().is_some_and(contains_quota_notice)
                })
                .map(|n| n.name.trim().chars().take(120).collect())
                .take(10)
                .collect();
            let detected_session_titles: Vec<String> = w
                .nodes
                .iter()
                .filter(|n| {
                    matches!(
                        n.control_type,
                        UiaControlType::Text | UiaControlType::TabItem | UiaControlType::ListItem
                    ) && n.name.trim().len() >= 3
                        && n.name.trim().len() <= 120
                })
                .map(|n| n.name.trim().to_string())
                .take(12)
                .collect();

            summaries.push(WindowAuditSummary {
                pid: w.process_id,
                process_name: w.process_name.clone(),
                executable_path: w.executable_path.clone(),
                hwnd_hex: format!("0x{:X}", w.hwnd),
                window_title: w.window_title.clone(),
                class_name: w.class_name.clone(),
                node_count: w.nodes.len(),
                accessibility_tree_exposed: w.accessibility_tree_exposed,
                detected_session_titles,
                detected_buttons,
                detected_continue_buttons,
                detected_stop_buttons,
                detected_inputs,
                detected_quota_notices,
                is_generating: insp.is_generating,
            });
        }

        if windows.is_empty() {
            notes.push(format!(
                "当前交互桌面未发现运行中的 {} 顶层窗口（若应用已关闭或当前命令运行于非交互桌面，请先在用户桌面打开应用后执行审计）。",
                self.app_name()
            ));
        } else if !any_exposed {
            notes.push(format!(
                "检测到 {} 窗口，但 Electron/Chromium 未向 Windows UIA 暴露完整 Accessibility Tree（仅返回顶层外壳节点）；自动续跑将如实返回 UIA_UNSUPPORTED 并提示人工继续，绝不使用坐标盲点。",
                self.app_name()
            ));
        } else {
            notes.push(format!(
                "{} 已向 Windows UIA 暴露内容控件树，可基于语义控件与 Pattern 执行安全续跑。",
                self.app_name()
            ));
        }

        AppUiaAuditReport {
            app_name: self.app_name().to_string(),
            windows_found: windows.len(),
            windows: summaries,
            accessibility_exposed: any_exposed,
            notes,
        }
    }
}

/// 根据客户端类型返回对应独立 UIA Adapter。
pub fn adapter_for(client: ResumeClientKind) -> Box<dyn UiaAppAdapter> {
    match client {
        ResumeClientKind::Codex => Box::new(CodexUiaAdapter),
        ResumeClientKind::AntigravityDesktop | ResumeClientKind::AntigravityCli => {
            Box::new(AntigravityUiaAdapter)
        }
    }
}

// =============================================================================
// Adapter A: OpenAI Codex Desktop
// =============================================================================

pub struct CodexUiaAdapter;

impl CodexUiaAdapter {
    pub fn is_codex_desktop_exe(
        executable_path: &str,
        process_name: &str,
        window_title: &str,
    ) -> bool {
        let path_l = executable_path.to_ascii_lowercase();
        let name_l = process_name.to_ascii_lowercase();
        let title_l = window_title.to_ascii_lowercase();

        // 实测 MSIX 安装路径：C:\Program Files\WindowsApps\OpenAI.Codex_<ver>_x64__...\app\ChatGPT.exe
        if path_l.contains("openai.codex") {
            return true;
        }
        if (name_l == "codex.exe" || name_l == "codex desktop.exe")
            && !path_l.contains("agent-awake")
        {
            return true;
        }
        // 某些预览版以 Electron 托管且路径包含 \openai\codex\ 或窗口标题明确为 Codex
        if path_l.contains(r"\openai\codex\")
            && (name_l == "chatgpt.exe" || name_l == "electron.exe")
        {
            return true;
        }
        if name_l == "chatgpt.exe" && title_l.contains("codex") && path_l.contains("windowsapps") {
            return true;
        }
        false
    }
}

impl UiaAppAdapter for CodexUiaAdapter {
    fn app_name(&self) -> &'static str {
        "OpenAI Codex Desktop"
    }

    fn matches_process(
        &self,
        executable_path: &str,
        process_name: &str,
        window_title: &str,
    ) -> bool {
        Self::is_codex_desktop_exe(executable_path, process_name, window_title)
    }

    fn verify_target_session(
        &self,
        windows: &[UiaWindowSnapshot],
        spec: &TargetSessionSpec,
    ) -> TargetMatchOutcome {
        verify_session_common(self.app_name(), windows, spec, |exe, proc_name, title| {
            Self::is_codex_desktop_exe(exe, proc_name, title)
        })
    }

    fn inspect_ui_state(&self, window: &UiaWindowSnapshot) -> UiSessionInspection {
        inspect_chat_ui_common(window, "Codex")
    }
}

// =============================================================================
// Adapter B: Google Antigravity Desktop
// =============================================================================

pub struct AntigravityUiaAdapter;

impl AntigravityUiaAdapter {
    pub fn is_antigravity_desktop_exe(
        executable_path: &str,
        process_name: &str,
        _window_title: &str,
    ) -> bool {
        let path_l = executable_path.to_ascii_lowercase();
        let name_l = process_name.to_ascii_lowercase();
        if path_l.contains("agent-awake") {
            return false;
        }
        name_l == "antigravity.exe" || path_l.contains(r"\antigravity\antigravity.exe")
    }
}

impl UiaAppAdapter for AntigravityUiaAdapter {
    fn app_name(&self) -> &'static str {
        "Google Antigravity"
    }

    fn matches_process(
        &self,
        executable_path: &str,
        process_name: &str,
        window_title: &str,
    ) -> bool {
        Self::is_antigravity_desktop_exe(executable_path, process_name, window_title)
    }

    fn verify_target_session(
        &self,
        windows: &[UiaWindowSnapshot],
        spec: &TargetSessionSpec,
    ) -> TargetMatchOutcome {
        verify_session_common(self.app_name(), windows, spec, |exe, proc_name, title| {
            Self::is_antigravity_desktop_exe(exe, proc_name, title)
        })
    }

    fn inspect_ui_state(&self, window: &UiaWindowSnapshot) -> UiSessionInspection {
        inspect_chat_ui_common(window, "Antigravity")
    }
}

// =============================================================================
// 多重防发错会话校验 + 安全动作执行 + 生成状态验证
// =============================================================================

fn verify_session_common<F>(
    app_name: &str,
    windows: &[UiaWindowSnapshot],
    spec: &TargetSessionSpec,
    proc_matcher: F,
) -> TargetMatchOutcome
where
    F: Fn(&str, &str, &str) -> bool,
{
    let app_windows: Vec<&UiaWindowSnapshot> = windows
        .iter()
        .filter(|w| proc_matcher(&w.executable_path, &w.process_name, &w.window_title))
        .collect();

    if app_windows.is_empty() {
        return TargetMatchOutcome::TargetNotFound {
            reason: format!("未找到运行中的 {app_name} 顶层窗口"),
        };
    }

    let exposed_windows: Vec<&UiaWindowSnapshot> = app_windows
        .iter()
        .copied()
        .filter(|w| w.accessibility_tree_exposed)
        .collect();

    if exposed_windows.is_empty() {
        return TargetMatchOutcome::UiaUnsupported {
            reason: format!(
                "已定位到 {app_name} 窗口，但应用未向 Windows UIA 暴露完整 Accessibility Tree（禁止坐标盲点，需人工手动继续）"
            ),
        };
    }

    // 必须至少具备可验证的会话标题或任务标识/关键词；绝不允许仅凭应用进程名就盲发“继续”
    let session_title = spec
        .session_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let fingerprint = spec
        .task_fingerprint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let thread_id = spec
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let keywords: Vec<&str> = spec
        .keywords
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| s.len() >= 2)
        .collect();

    if session_title.is_none() && fingerprint.is_none() && keywords.is_empty() {
        return TargetMatchOutcome::TargetUnverified {
            reason: "待恢复任务缺少可验证的会话标题或任务指纹，为防止发错会话已中止".to_string(),
        };
    }

    let mut matched_candidates: Vec<(&UiaWindowSnapshot, String)> = Vec::new();
    let mut rejection_notes = Vec::new();

    for w in &exposed_windows {
        // 校验 1：若记录了应用进程路径，确认可执行文件名/包前缀一致（允许同包版本升级目录差异）
        if let Some(expected_path) = spec.app_path.as_deref().filter(|s| !s.trim().is_empty()) {
            let exp_exe = std::path::Path::new(expected_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let cur_exe = w.process_name.to_ascii_lowercase();
            if !exp_exe.is_empty() && !cur_exe.is_empty() && exp_exe != cur_exe {
                rejection_notes.push(format!(
                    "窗口 0x{:X} 进程不匹配（期望 {exp_exe}，实际 {cur_exe}）",
                    w.hwnd
                ));
                continue;
            }
        }

        // 拼接窗口标题与可见 UIA 文本节点用于交叉核验
        let corpus = collect_visible_text_corpus(w);
        let corpus_lower = corpus.to_ascii_lowercase();
        let title_lower = w.window_title.to_ascii_lowercase();

        // 校验 2：会话标题匹配（优先精确/子串匹配可见会话区或窗口标题，且要求不能仅靠宽泛词）
        let title_matched = match session_title {
            Some(st) => {
                let st_l = st.to_ascii_lowercase();
                let st_clean = strip_agent_prefix(&st_l);
                (!st_clean.is_empty()
                    && (corpus_lower.contains(&st_clean) || title_lower.contains(&st_clean)))
                    || corpus_lower.contains(&st_l)
            }
            None => false,
        };

        // 校验 3：任务标识 / Thread ID / 关键词指纹匹配
        let id_matched = thread_id
            .map(|tid| {
                let short = &tid[..tid.len().min(12)];
                corpus_lower.contains(&tid.to_ascii_lowercase())
                    || corpus_lower.contains(&short.to_ascii_lowercase())
            })
            .unwrap_or(false)
            || fingerprint
                .map(|fp| corpus_lower.contains(&fp.to_ascii_lowercase()))
                .unwrap_or(false)
            || keywords
                .iter()
                .any(|kw| corpus_lower.contains(&kw.to_ascii_lowercase()));

        // 严格防误判规则：
        // - 若同时提供了 session_title 和 (fingerprint / keywords)，必须两者都通过！
        // - 禁止“仅窗口标题模糊命中但页面内容完全不匹配”！
        let verified = match (
            session_title.is_some(),
            fingerprint.is_some() || !keywords.is_empty(),
        ) {
            (true, true) => title_matched && id_matched,
            (true, false) => title_matched && has_active_session_nodes(w, session_title.unwrap()),
            (false, true) => id_matched,
            (false, false) => false,
        };

        if !verified {
            rejection_notes.push(format!(
                "窗口 0x{:X} (`{}`) 未通过多重核验 (title_matched={title_matched}, id_matched={id_matched})",
                w.hwnd, w.window_title
            ));
            continue;
        }

        // 校验 4：检查单窗口内是否存在多个同名/歧义活动会话项（如同时打开多个匹配标签）
        let matching_tab_count = count_ambiguous_matching_tabs(w, session_title, fingerprint);
        if matching_tab_count > 1 {
            return TargetMatchOutcome::TargetUnverified {
                reason: format!(
                    "在窗口 `{}` 中检测到 {matching_tab_count} 个无法区分的候选会话标签，为防止发错对话已中止",
                    w.window_title
                ),
            };
        }

        let evidence = format!(
            "PID={} HWND=0x{:X} Proc={} Title=`{}` (title_ok={title_matched}, id_ok={id_matched})",
            w.process_id, w.hwnd, w.process_name, w.window_title
        );
        matched_candidates.push((w, evidence));
    }

    match matched_candidates.len() {
        0 => TargetMatchOutcome::TargetUnverified {
            reason: format!(
                "未能在 {app_name} 当前界面确认目标会话，禁止发送任何内容（{}）",
                if rejection_notes.is_empty() {
                    "当前页面与目标会话不匹配".to_string()
                } else {
                    rejection_notes.join("; ")
                }
            ),
        },
        1 => {
            let (win, evidence) = matched_candidates.remove(0);
            TargetMatchOutcome::Matched {
                window: win.clone(),
                match_evidence: evidence,
            }
        }
        n => TargetMatchOutcome::TargetUnverified {
            reason: format!(
                "发现 {n} 个均可能匹配的 {app_name} 候选窗口，存在歧义，为防发错会话已禁止自动操作"
            ),
        },
    }
}

fn strip_agent_prefix(lower: &str) -> String {
    let mut s = lower.trim().to_string();
    for prefix in [
        "codex · ",
        "codex - ",
        "antigravity · ",
        "antigravity - ",
        "[desktop uia] ",
        "[desktop 交互] ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim().to_string();
        }
    }
    s
}

fn collect_visible_text_corpus(w: &UiaWindowSnapshot) -> String {
    let mut parts = Vec::with_capacity(w.nodes.len() + 1);
    parts.push(w.window_title.clone());
    for n in &w.nodes {
        if n.is_offscreen {
            continue;
        }
        if !n.name.trim().is_empty() {
            parts.push(n.name.trim().to_string());
        }
        if let Some(v) = &n.value {
            if !v.trim().is_empty() {
                parts.push(v.trim().to_string());
            }
        }
    }
    parts.join("\n")
}

fn has_active_session_nodes(w: &UiaWindowSnapshot, session_title: &str) -> bool {
    let clean = strip_agent_prefix(&session_title.to_ascii_lowercase());
    if clean.is_empty() {
        return false;
    }
    w.nodes.iter().any(|n| {
        !n.is_offscreen
            && n.depth >= 1
            && (n.name.to_ascii_lowercase().contains(&clean)
                || n.value
                    .as_deref()
                    .is_some_and(|v| v.to_ascii_lowercase().contains(&clean)))
    })
}

fn count_ambiguous_matching_tabs(
    w: &UiaWindowSnapshot,
    session_title: Option<&str>,
    fingerprint: Option<&str>,
) -> usize {
    let needle = session_title
        .map(|s| strip_agent_prefix(&s.to_ascii_lowercase()))
        .filter(|s| !s.is_empty())
        .or_else(|| fingerprint.map(|s| s.to_ascii_lowercase()));
    let Some(needle) = needle else {
        return 0;
    };
    w.nodes
        .iter()
        .filter(|n| {
            !n.is_offscreen
                && n.control_type == UiaControlType::TabItem
                && n.name.to_ascii_lowercase().contains(&needle)
        })
        .count()
}

fn inspect_chat_ui_common(window: &UiaWindowSnapshot, app_tag: &str) -> UiSessionInspection {
    let stop_btn = window
        .nodes
        .iter()
        .find(|n| is_stop_button_node(n) && n.is_visible_and_enabled())
        .cloned();

    let streaming_text = window.nodes.iter().any(|n| {
        !n.is_offscreen
            && matches!(n.control_type, UiaControlType::Text | UiaControlType::Group)
            && is_generating_status_text(&n.name)
    });

    let is_generating = stop_btn.is_some() || streaming_text;

    let quota_node = window.nodes.iter().find(|n| {
        !n.is_offscreen
            && (contains_quota_notice(&n.name)
                || n.value.as_deref().is_some_and(contains_quota_notice))
    });

    // 仅在非生成中时考虑 Continue/Retry 按钮；仍检查可见且启用
    let continue_button = window
        .nodes
        .iter()
        .find(|n| is_continue_button_node(n) && n.is_visible_and_enabled())
        .cloned();

    let send_button = window
        .nodes
        .iter()
        .find(|n| is_send_button_node(n) && !n.is_offscreen)
        .cloned();

    let input_box = window
        .nodes
        .iter()
        .rev() // 聊天输入框通常位于页面底部，逆序优先命中主输入框而非顶部搜索框
        .find(|n| is_chat_input_node(n) && !n.is_offscreen)
        .cloned();

    let (input_box_text, input_box_text_known) = match &input_box {
        Some(inp) => match &inp.value {
            Some(v) => (Some(v.clone()), true),
            None => (None, false),
        },
        None => (None, false),
    };

    // 计算当前消息区文本摘要哈希，用于动作后 5–30 秒验证是否出现新助手内容
    let mut hasher = DefaultHasher::new();
    for n in &window.nodes {
        if !n.is_offscreen
            && matches!(
                n.control_type,
                UiaControlType::Text | UiaControlType::Document | UiaControlType::ListItem
            )
        {
            n.name.hash(&mut hasher);
            if let Some(v) = &n.value {
                v.hash(&mut hasher);
            }
        }
    }
    let message_digest = format!("{:016x}", hasher.finish());

    let summary = format!(
        "{app_tag} UI: generating={}, quota_notice={}, continue_btn={}, input_box={}",
        is_generating,
        quota_node.is_some(),
        continue_button
            .as_ref()
            .map(|b| b.name.trim())
            .unwrap_or("无"),
        input_box
            .as_ref()
            .map(|i| format!(
                "{}(en={}, empty={})",
                if i.name.trim().is_empty() {
                    "Edit"
                } else {
                    i.name.trim()
                },
                i.is_enabled,
                i.value
                    .as_deref()
                    .map(|v| v.trim().is_empty())
                    .unwrap_or(false)
            ))
            .unwrap_or_else(|| "无".to_string())
    );

    UiSessionInspection {
        is_generating,
        stop_button_name: stop_btn.map(|b| b.name),
        quota_notice_detected: quota_node.is_some(),
        quota_notice_text: quota_node.map(|n| n.name.trim().chars().take(120).collect()),
        continue_button,
        input_box,
        input_box_text,
        input_box_text_known,
        send_button,
        message_digest,
        summary,
    }
}

/// 严格按优先级执行单次 UIA 续跑动作：
/// 1. 优先点击可见、Enabled 且属于已验证目标会话的 Continue/Retry 按钮 (`InvokePattern`)；
/// 2. 无按钮且确认处于暂停态 + 非生成中 + 输入框为空时，才使用输入框回退（`ValuePattern`/受保护剪贴板 + 单次 Enter）；
/// 3. 输入框不为空、状态不确定或正在生成中 -> 直接中止并返回人工介入，绝不盲输。
pub fn execute_uia_resume_action(
    backend: &dyn UiaBackend,
    window: &UiaWindowSnapshot,
    inspection: &UiSessionInspection,
) -> UiaActionResult {
    if inspection.is_generating {
        return UiaActionResult::Aborted {
            reason: "目标会话当前正在生成中，无需重复触发".to_string(),
            needs_manual: false,
        };
    }

    if let Err(err) = backend.ensure_window_accessible(window.hwnd) {
        return UiaActionResult::Failed {
            reason: format!("无法将目标窗口恢复到可访问状态: {err}"),
        };
    }

    // 优先级 1：点击可见且启用的 Continue / Retry 按钮
    if let Some(btn) = &inspection.continue_button {
        if btn.is_visible_and_enabled() && (btn.has_invoke || btn.has_legacy) {
            return match backend.invoke_button(window.hwnd, btn) {
                Ok(method) => UiaActionResult::InvokedButton {
                    button_name: btn.name.clone(),
                    method,
                },
                Err(err) => UiaActionResult::Failed { reason: err },
            };
        }
    }

    // 优先级 2：输入框回退机制（严格前置条件：存在可用输入框 + 明确确认输入框为空 + 非生成中）
    let Some(inp) = &inspection.input_box else {
        return UiaActionResult::Aborted {
            reason:
                "未找到可用的 Continue/Retry 按钮，也未定位到可用的目标会话输入框，需人工手动继续"
                    .to_string(),
            needs_manual: true,
        };
    };

    if !inp.is_visible_and_enabled() {
        return UiaActionResult::Aborted {
            reason: "目标会话输入框当前不可用或不可见，已放弃自动输入，等待人工处理".to_string(),
            needs_manual: true,
        };
    }

    if !inspection.input_box_text_known {
        return UiaActionResult::Aborted {
            reason: "无法可靠读取输入框现有内容，为防止覆盖用户草稿已放弃自动输入".to_string(),
            needs_manual: true,
        };
    }

    if let Some(existing) = &inspection.input_box_text {
        if !existing.trim().is_empty() {
            return UiaActionResult::Aborted {
                reason:
                    "检测到输入框中已有未发送内容，为避免覆盖用户输入已放弃自动续跑，请人工处理"
                        .to_string(),
                needs_manual: true,
            };
        }
    }

    match backend.submit_input_text(window.hwnd, inp, DEFAULT_UIA_CONTINUE_TEXT) {
        Ok(method) => UiaActionResult::SubmittedInput {
            method,
            text: DEFAULT_UIA_CONTINUE_TEXT.to_string(),
        },
        Err(err) => UiaActionResult::Failed { reason: err },
    }
}

/// 验证点击按钮或发送 Enter 后是否真正进入生成状态（绝不把点击动作本身当作成功）。
pub fn verify_generation_started(
    before: &UiSessionInspection,
    after: &UiSessionInspection,
) -> Option<String> {
    if after.is_generating {
        return Some(format!(
            "检测到生成中状态（停止按钮：{}）",
            after.stop_button_name.as_deref().unwrap_or("生成中标识")
        ));
    }
    // 输入框由可用切换为禁用/忙碌态
    let before_input_enabled = before.input_box.as_ref().is_some_and(|n| n.is_enabled);
    let after_input_disabled = after.input_box.as_ref().is_some_and(|n| !n.is_enabled);
    if before_input_enabled && after_input_disabled {
        return Some("输入框已切换为生成锁定状态".to_string());
    }
    // 原本存在的 Continue/Retry 按钮消失且消息区域出现新内容
    if before.message_digest != after.message_digest && !after.quota_notice_detected {
        return Some("目标会话消息区域已出现新的助手内容变化".to_string());
    }
    None
}

fn is_continue_button_node(n: &UiaNodeInfo) -> bool {
    if n.control_type != UiaControlType::Button {
        return false;
    }
    let name = n.name.trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > 40 {
        return false;
    }
    // 排除危险审批按钮（绝不允许自动批准高风险操作！）
    if is_approval_or_dangerous_button(&name) {
        return false;
    }
    CONTINUE_BUTTON_LABELS
        .iter()
        .any(|lbl| name == *lbl || name.starts_with(lbl))
}

fn is_stop_button_node(n: &UiaNodeInfo) -> bool {
    if n.control_type != UiaControlType::Button {
        return false;
    }
    let name = n.name.trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > 40 {
        return false;
    }
    STOP_BUTTON_LABELS
        .iter()
        .any(|lbl| name == *lbl || name.contains(lbl))
}

fn is_send_button_node(n: &UiaNodeInfo) -> bool {
    if n.control_type != UiaControlType::Button {
        return false;
    }
    let name = n.name.trim().to_ascii_lowercase();
    SEND_BUTTON_LABELS
        .iter()
        .any(|lbl| name == *lbl || name.starts_with(lbl))
}

fn is_approval_or_dangerous_button(lower_name: &str) -> bool {
    [
        "approve",
        "allow",
        "accept all",
        "run command",
        "execute",
        "delete",
        "批准",
        "允许",
        "同意执行",
        "运行命令",
        "删除",
    ]
    .iter()
    .any(|kw| lower_name.contains(kw))
}

fn is_generating_status_text(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() || lower.len() > 80 {
        return false;
    }
    [
        "generating",
        "thinking...",
        "working...",
        "streaming",
        "正在生成",
        "思考中",
        "生成中",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn contains_quota_notice(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    QUOTA_NOTICE_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn is_chat_input_node(n: &UiaNodeInfo) -> bool {
    let is_edit_type = matches!(n.control_type, UiaControlType::Edit)
        || (matches!(
            n.control_type,
            UiaControlType::Document | UiaControlType::Custom
        ) && n.aria_role.eq_ignore_ascii_case("textbox"));
    if !is_edit_type {
        return false;
    }
    let lower_name = n.name.to_ascii_lowercase();
    let lower_id = n.automation_id.to_ascii_lowercase();
    // 排除搜索框、筛选框、密码框
    for exclude in [
        "search", "filter", "find", "password", "pin", "搜索", "查找", "筛选", "密码",
    ] {
        if lower_name.contains(exclude) || lower_id.contains(exclude) {
            return false;
        }
    }
    true
}
