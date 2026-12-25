//! Codex Desktop 与 Google Antigravity 独立 UIA Adapter 实现。
//!
//! 严格拆分为三个独立步骤：
//! 1. 应用身份识别 (`identify_application`)：综合包族名 (AppX PackageFamilyName)、可执行路径、进程名、窗口类名与 UIA 结构特征，
//!    精确区分 Codex Desktop（窗口标题本身即为 `ChatGPT`，包族名 `OpenAI.Codex_*`）与普通 ChatGPT Desktop，禁止误认；
//! 2. 窗口定位与全量枚举 (`candidate_filter`)：枚举全部候选顶层窗口，逐个核验，绝不在第一个窗口失败就停止；
//! 3. 会话主动导航与四态身份核验 (`search_and_switch_target_session` + `verify_active_session`)：
//!    - 彻底拆分 `MATCHED` / `MISMATCHED` / `UNAVAILABLE` / `AMBIGUOUS`；
//!    - 绝不把顶层窗口标题 `ChatGPT` 当作当前会话标题；
//!    - Thread ID 不可获取 (`UNAVAILABLE`) 不等同于不匹配；
//!    - 任何关键字段 `MISMATCHED` 或 `AMBIGUOUS` 均硬禁止发送；
//!    - 绝不使用固定坐标盲点。

use crate::models::ResumeClientKind;
use crate::uia::types::{
    is_synthetic_placeholder_title, ActiveSessionCapture, AppIdentityVerdict, AppUiaAuditReport,
    FieldMatchState, NavigationOutcome, SessionVerificationReport, TargetSessionSpec,
    UiSessionInspection, UiaActionResult, UiaBackend, UiaControlType, UiaNodeInfo,
    UiaWindowSnapshot, VerificationVerdict, WindowAuditSummary,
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

const SIDEBAR_TOGGLE_LABELS: &[&str] = &[
    "toggle sidebar",
    "open sidebar",
    "show sidebar",
    "expand sidebar",
    "展开侧边栏",
    "打开侧边栏",
    "显示侧边栏",
    "切换侧边栏",
    "边栏",
];

const QUOTA_NOTICE_KEYWORDS: &[&str] = &[
    "usage limit",
    "rate limit",
    "quota",
    "too many requests",
    "hit your limit",
    "达到使用上限",
    "使用上限",
    "额度",
    "配额",
    "限额",
    "达到限制",
    "次数已用完",
];

const GENERIC_CHROME_TITLES: &[&str] = &[
    "chatgpt",
    "codex",
    "antigravity",
    "new chat",
    "新对话",
    "新线程",
    "搜索",
    "search",
    "设置",
    "settings",
    "项目",
    "projects",
    "历史",
    "history",
    "停止",
    "stop",
    "发送",
    "send",
    "继续",
    "continue",
    "你说：",
    "chatgpt 说：",
    "you said:",
    "chatgpt said:",
    "最近",
    "recent",
    "conversation log",
    "最新一条回复",
    "latest reply",
];

/// 单应用 UIA Adapter 抽象接口。
pub trait UiaAppAdapter: Send + Sync {
    fn app_name(&self) -> &'static str;

    /// 粗筛可能属于本应用的候选窗口（枚举阶段使用，绝不漏检，精确认定交由 `identify_application`）。
    fn is_candidate_window(
        &self,
        executable_path: &str,
        process_name: &str,
        package_family_name: Option<&str>,
        window_title: &str,
    ) -> bool;

    /// 步骤 1：独立的应用身份核验（严格区分 Codex Desktop 与普通 ChatGPT Desktop）。
    fn identify_application(&self, window: &UiaWindowSnapshot) -> AppIdentityVerdict;

    /// 步骤 3：针对单个已确认应用窗口执行四态会话身份核验（绝不将顶层窗口标题 `ChatGPT` 当会话标题）。
    fn verify_active_session(
        &self,
        window: &UiaWindowSnapshot,
        spec: &TargetSessionSpec,
    ) -> SessionVerificationReport;

    /// 只读捕获当前窗口正在展示的活动会话信息（供“绑定当前会话”人工确认弹窗使用）。
    fn capture_active_session(&self, window: &UiaWindowSnapshot) -> ActiveSessionCapture;

    /// 在目标应用窗口内通过 UIA 左侧栏 / 项目树 / 搜索框主动寻找并切换至目标会话（零固定坐标）。
    fn search_and_switch_target_session(
        &self,
        backend: &dyn UiaBackend,
        window: &UiaWindowSnapshot,
        spec: &TargetSessionSpec,
    ) -> NavigationOutcome;

    /// 检查已验证目标窗口内的界面控件状态（生成中、额度提示、继续按钮、输入框、消息摘要）。
    fn inspect_ui_state(&self, window: &UiaWindowSnapshot) -> UiSessionInspection;

    /// 生成只读控件树审计摘要。
    fn audit_windows(&self, windows: &[UiaWindowSnapshot]) -> AppUiaAuditReport {
        let mut summaries = Vec::with_capacity(windows.len());
        let mut any_exposed = false;
        let mut notes = Vec::new();

        for w in windows {
            let app_verdict = self.identify_application(w);
            let verdict_str = match &app_verdict {
                AppIdentityVerdict::Confirmed { evidence } => format!("CONFIRMED: {evidence}"),
                AppIdentityVerdict::Rejected { reason } => format!("REJECTED: {reason}"),
            };
            if matches!(app_verdict, AppIdentityVerdict::Confirmed { .. })
                && w.accessibility_tree_exposed
            {
                any_exposed = true;
            }
            let insp = self.inspect_ui_state(w);
            let capture = self.capture_active_session(w);
            let sidebar_samples: Vec<String> = extract_sidebar_session_nodes(w)
                .into_iter()
                .map(|n| format!("{} [{}]", n.name.trim(), n.control_type.label()))
                .take(15)
                .collect();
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
            let detected_search_boxes: Vec<String> = w
                .nodes
                .iter()
                .filter(|n| is_search_input_node(n))
                .map(|n| {
                    format!(
                        "{} [type={}, val_pat={}]",
                        n.name.trim(),
                        n.control_type.label(),
                        n.has_value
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

            summaries.push(WindowAuditSummary {
                pid: w.process_id,
                process_name: w.process_name.clone(),
                executable_path: w.executable_path.clone(),
                package_family_name: w.package_family_name.clone(),
                hwnd_hex: format!("0x{:X}", w.hwnd),
                window_title: w.window_title.clone(),
                class_name: w.class_name.clone(),
                node_count: w.nodes.len(),
                accessibility_tree_exposed: w.accessibility_tree_exposed,
                app_identity_verdict: verdict_str,
                current_session_title: capture.current_session_title,
                sidebar_session_samples: sidebar_samples,
                detected_buttons,
                detected_continue_buttons,
                detected_stop_buttons,
                detected_inputs,
                detected_search_boxes,
                detected_quota_notices,
                is_generating: insp.is_generating,
            });
        }

        if windows.is_empty() {
            notes.push(format!(
                "当前交互桌面未发现运行中的 {} 候选顶层窗口。",
                self.app_name()
            ));
        } else if !any_exposed {
            notes.push(format!(
                "已发现候选窗口，但未确认可访问的 {} UIA Accessibility Tree；绝不使用坐标盲点。",
                self.app_name()
            ));
        } else {
            notes.push(format!(
                "{} 应用身份已确认且 UIA 控件树可访问，支持会话搜索切换与四态身份核验。",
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
    fn has_codex_ui_signature(window: &UiaWindowSnapshot) -> bool {
        window.nodes.iter().any(|n| {
            let name_l = n.name.to_ascii_lowercase();
            name_l.contains("和 codex 一起工作")
                || name_l.contains("work with codex")
                || name_l.contains("message codex")
                || name_l.contains("ask codex")
                || (n.control_type == UiaControlType::Document && name_l.contains("codex"))
        })
    }
}

impl UiaAppAdapter for CodexUiaAdapter {
    fn app_name(&self) -> &'static str {
        "OpenAI Codex Desktop"
    }

    fn is_candidate_window(
        &self,
        executable_path: &str,
        process_name: &str,
        package_family_name: Option<&str>,
        window_title: &str,
    ) -> bool {
        let path_l = executable_path.to_ascii_lowercase();
        let name_l = process_name.to_ascii_lowercase();
        let pkg_l = package_family_name.unwrap_or("").to_ascii_lowercase();
        let title_l = window_title.to_ascii_lowercase();

        if path_l.contains("agent-awake") {
            return false;
        }
        // 粗筛覆盖所有可能托管 Codex Desktop 的候选窗口（含标题/进程名为 ChatGPT 的 MSIX 包）
        pkg_l.starts_with("openai.codex")
            || path_l.contains("openai.codex")
            || path_l.contains(r"\openai\codex\")
            || name_l == "codex.exe"
            || name_l == "codex desktop.exe"
            || name_l == "chatgpt.exe"
            || title_l.contains("codex")
    }

    /// 独立应用身份识别：综合 MSIX 包族名、可执行路径、窗口类名与 UIA 界面特征，
    /// 绝不因窗口标题是 `ChatGPT` 就误拒 Codex Desktop，也绝不将普通 ChatGPT Desktop 误认为 Codex！
    fn identify_application(&self, window: &UiaWindowSnapshot) -> AppIdentityVerdict {
        let path_l = window.executable_path.to_ascii_lowercase();
        let name_l = window.process_name.to_ascii_lowercase();
        let pkg_l = window
            .package_family_name
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let cls_l = window.class_name.to_ascii_lowercase();
        let has_codex_ui = Self::has_codex_ui_signature(window);

        // 0. 严格排除输入法浮窗与非应用主窗口（如搜狗输入法附着在进程上的 SoPY_Status / IME 等）
        if is_non_app_helper_window(window) {
            return AppIdentityVerdict::Rejected {
                reason: format!(
                    "窗口 0x{:X} (class=`{}`, title=`{}`) 属于输入法或系统辅助窗口，已排除",
                    window.hwnd, window.class_name, window.window_title
                ),
            };
        }

        // 1. 最强权威依据：MSIX PackageFamilyName 属于 `OpenAI.Codex_*` 或安装路径位于 `\WindowsApps\OpenAI.Codex_*`
        if pkg_l.starts_with("openai.codex")
            || path_l.contains("openai.codex_")
            || path_l.contains(r"\openai\codex\")
        {
            return AppIdentityVerdict::Confirmed {
                evidence: format!(
                    "MSIX/路径确认为 OpenAI Codex Desktop (pkg={:?}, exe={}, class={})",
                    window.package_family_name, window.process_name, window.class_name
                ),
            };
        }

        // 2. 明确排除普通 ChatGPT Desktop 客户端（包族名为 OpenAI.ChatGPT* 且界面无 Codex 工作区特征）
        if pkg_l.starts_with("openai.chatgpt") || path_l.contains("openai.chatgpt") {
            if has_codex_ui {
                return AppIdentityVerdict::Confirmed {
                    evidence: format!(
                        "ChatGPT 容器中检测到明确的 Codex 工作区界面特征 (pkg={:?})",
                        window.package_family_name
                    ),
                };
            }
            return AppIdentityVerdict::Rejected {
                reason: format!(
                    "窗口 0x{:X} 属于普通 ChatGPT Desktop 客户端 (pkg={:?})，非 Codex Desktop，已排除",
                    window.hwnd, window.package_family_name
                ),
            };
        }

        // 3. 独立安装的 Codex Desktop 可执行文件（排除普通浏览器与无关 Electron 应用）
        if (name_l == "codex.exe" || name_l == "codex desktop.exe")
            && (cls_l.contains("chrome_widgetwin") || window.accessibility_tree_exposed)
        {
            return AppIdentityVerdict::Confirmed {
                evidence: format!("独立 Codex Desktop 进程 ({})", window.executable_path),
            };
        }

        // 4. 未知路径下的 ChatGPT.exe：仅当界面明确暴露 Codex 专属控件结构时才采信，禁止仅凭标题 ChatGPT 误认
        if name_l == "chatgpt.exe" && has_codex_ui {
            return AppIdentityVerdict::Confirmed {
                evidence: "通过 UIA 界面特征确认 Codex Desktop（含 Codex 专属输入框/文档结构）"
                    .to_string(),
            };
        }

        AppIdentityVerdict::Rejected {
            reason: format!(
                "窗口 0x{:X} (exe=`{}`, pkg={:?}, title=`{}`) 未通过 Codex Desktop 应用身份核验",
                window.hwnd, window.process_name, window.package_family_name, window.window_title
            ),
        }
    }

    fn verify_active_session(
        &self,
        window: &UiaWindowSnapshot,
        spec: &TargetSessionSpec,
    ) -> SessionVerificationReport {
        verify_active_session_common(self, window, spec)
    }

    fn capture_active_session(&self, window: &UiaWindowSnapshot) -> ActiveSessionCapture {
        capture_active_session_common(window, "Codex")
    }

    fn search_and_switch_target_session(
        &self,
        backend: &dyn UiaBackend,
        window: &UiaWindowSnapshot,
        spec: &TargetSessionSpec,
    ) -> NavigationOutcome {
        search_and_switch_common(backend, window, spec, ResumeClientKind::Codex)
    }

    fn inspect_ui_state(&self, window: &UiaWindowSnapshot) -> UiSessionInspection {
        inspect_chat_ui_common(window, "Codex")
    }
}

// =============================================================================
// Adapter B: Google Antigravity Desktop
// =============================================================================

pub struct AntigravityUiaAdapter;

impl UiaAppAdapter for AntigravityUiaAdapter {
    fn app_name(&self) -> &'static str {
        "Google Antigravity"
    }

    fn is_candidate_window(
        &self,
        executable_path: &str,
        process_name: &str,
        _package_family_name: Option<&str>,
        _window_title: &str,
    ) -> bool {
        let path_l = executable_path.to_ascii_lowercase();
        let name_l = process_name.to_ascii_lowercase();
        if path_l.contains("agent-awake") {
            return false;
        }
        name_l == "antigravity.exe" || path_l.contains(r"\antigravity\antigravity.exe")
    }

    fn identify_application(&self, window: &UiaWindowSnapshot) -> AppIdentityVerdict {
        if is_non_app_helper_window(window) {
            return AppIdentityVerdict::Rejected {
                reason: format!(
                    "窗口 0x{:X} (class=`{}`) 属于输入法或系统辅助窗口，已排除",
                    window.hwnd, window.class_name
                ),
            };
        }
        if self.is_candidate_window(
            &window.executable_path,
            &window.process_name,
            window.package_family_name.as_deref(),
            &window.window_title,
        ) {
            AppIdentityVerdict::Confirmed {
                evidence: format!("Google Antigravity 进程 ({})", window.executable_path),
            }
        } else {
            AppIdentityVerdict::Rejected {
                reason: format!("进程 `{}` 非 Google Antigravity", window.process_name),
            }
        }
    }

    fn verify_active_session(
        &self,
        window: &UiaWindowSnapshot,
        spec: &TargetSessionSpec,
    ) -> SessionVerificationReport {
        verify_active_session_common(self, window, spec)
    }

    fn capture_active_session(&self, window: &UiaWindowSnapshot) -> ActiveSessionCapture {
        capture_active_session_common(window, "Antigravity")
    }

    fn search_and_switch_target_session(
        &self,
        backend: &dyn UiaBackend,
        window: &UiaWindowSnapshot,
        spec: &TargetSessionSpec,
    ) -> NavigationOutcome {
        search_and_switch_common(backend, window, spec, ResumeClientKind::AntigravityDesktop)
    }

    fn inspect_ui_state(&self, window: &UiaWindowSnapshot) -> UiSessionInspection {
        inspect_chat_ui_common(window, "Antigravity")
    }
}

// =============================================================================
// 四态会话身份核验（彻底分离 MATCHED / MISMATCHED / UNAVAILABLE / AMBIGUOUS）
// =============================================================================

fn verify_active_session_common(
    adapter: &dyn UiaAppAdapter,
    window: &UiaWindowSnapshot,
    spec: &TargetSessionSpec,
) -> SessionVerificationReport {
    let app_identity = match adapter.identify_application(window) {
        AppIdentityVerdict::Confirmed { evidence } => FieldMatchState::Matched(evidence),
        AppIdentityVerdict::Rejected { reason } => FieldMatchState::Mismatched(reason),
    };

    if app_identity.is_mismatched() {
        let reason = app_identity.detail().to_string();
        return SessionVerificationReport {
            hwnd: window.hwnd,
            window_title: window.window_title.clone(),
            app_identity,
            thread_id: FieldMatchState::Unavailable("应用身份未通过".into()),
            session_title: FieldMatchState::Unavailable("应用身份未通过".into()),
            project_membership: FieldMatchState::Unavailable("应用身份未通过".into()),
            message_fingerprint: FieldMatchState::Unavailable("应用身份未通过".into()),
            observed_current_title: None,
            observed_project: None,
            thread_id_exposed: false,
            verdict: VerificationVerdict::Mismatched { reason },
        };
    }

    // 区分“左侧导航栏”与“右侧主活动会话区”，避免左侧历史列表里恰好出现目标名字而误判当前已打开目标会话！
    let (sidebar_nodes, main_nodes) = partition_sidebar_and_main(window);
    let main_corpus = collect_nodes_text(&main_nodes);
    let main_lower = main_corpus.to_ascii_lowercase();
    let full_corpus = collect_nodes_text(&window.nodes.iter().collect::<Vec<_>>());
    let full_lower = full_corpus.to_ascii_lowercase();

    let observed_current_title =
        detect_current_active_session_title(window, &sidebar_nodes, &main_nodes);
    let observed_project = detect_current_project_hint(window, &sidebar_nodes, &main_nodes);

    // 1. Thread ID 四态核验：仅当 UIA 真实暴露独立 Thread ID / 会话 URL UUID 时才判 MATCHED/MISMATCHED；
    // 绝不把聊天长消息正文中偶然出现的随机 UUID 误判为 Thread ID 冲突！
    let exposed_uuids = extract_exposed_thread_uuids(&main_nodes);
    let thread_id_exposed = !exposed_uuids.is_empty();
    let thread_id = match spec
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => FieldMatchState::Unavailable("待恢复任务未提供 Thread ID".to_string()),
        Some(target_tid) => {
            let target_l = target_tid.to_ascii_lowercase();
            let short_l = target_l[..target_l.len().min(12)].to_string();
            if main_lower.contains(&target_l)
                || (short_l.len() >= 10 && main_lower.contains(&short_l))
            {
                FieldMatchState::Matched(format!("主会话区直接匹配 Thread ID ({short_l}...)"))
            } else if !exposed_uuids.is_empty() {
                FieldMatchState::Mismatched(format!(
                    "界面暴露的 Thread ID ({}) 与目标 ({short_l}...) 冲突",
                    exposed_uuids[0]
                ))
            } else {
                FieldMatchState::Unavailable(
                    "当前应用 UIA 控件树未暴露 Thread ID（正常现象，转入多字段交叉核验）"
                        .to_string(),
                )
            }
        }
    };

    // 2. 会话标题四态核验（严禁将顶层窗口标题 `ChatGPT` 当作当前会话标题！）
    let target_title_opt = spec.effective_real_title();
    let session_title = match target_title_opt {
        None => FieldMatchState::Unavailable(
            "待恢复任务缺少真实会话标题（建议刷新元数据或手动绑定）".to_string(),
        ),
        Some(target_title) => {
            let t_norm = normalize_match_text(target_title);
            let selected_matches: Vec<&UiaNodeInfo> = sidebar_nodes
                .iter()
                .copied()
                .filter(|n| n.is_selected && text_matches_title(&n.name, &t_norm))
                .collect();
            let selected_other: Option<&UiaNodeInfo> = sidebar_nodes.iter().copied().find(|n| {
                n.is_selected && !n.name.trim().is_empty() && !text_matches_title(&n.name, &t_norm)
            });

            // 检查是否存在多个同名标签同时处于活动/未区分状态
            let active_tab_matches = main_nodes
                .iter()
                .filter(|n| {
                    n.control_type == UiaControlType::TabItem
                        && text_matches_title(&n.name, &t_norm)
                })
                .count();

            if active_tab_matches > 1 || selected_matches.len() > 1 {
                FieldMatchState::Ambiguous(format!(
                    "检测到多个与 `{target_title}` 匹配的同名活动会话，存在歧义"
                ))
            } else if !selected_matches.is_empty() {
                FieldMatchState::Matched(format!("左侧栏当前选中会话匹配 `{target_title}`"))
            } else if let Some(other) = selected_other {
                FieldMatchState::Mismatched(format!(
                    "当前选中的是其他会话 `{}`，而非目标 `{target_title}`",
                    other.name.trim()
                ))
            } else if let Some(cur) = &observed_current_title {
                if text_matches_title(cur, &t_norm) {
                    FieldMatchState::Matched(format!("主会话标题匹配 `{cur}`"))
                } else if main_lower.contains(&t_norm) {
                    FieldMatchState::Matched(format!("主会话区包含完整标题 `{target_title}`"))
                } else {
                    FieldMatchState::Mismatched(format!(
                        "当前活动会话标题 `{cur}` 与目标 `{target_title}` 不一致"
                    ))
                }
            } else if main_lower.contains(&t_norm) {
                FieldMatchState::Matched(format!("主会话区文本命中目标标题 `{target_title}`"))
            } else if !main_nodes.is_empty() {
                FieldMatchState::Unavailable(
                    "当前界面未在主会话顶部明确暴露可区分的会话标题".to_string(),
                )
            } else {
                FieldMatchState::Unavailable("主会话区节点为空".to_string())
            }
        }
    };

    // 3. 所属项目 / 工作目录四态核验
    let project_membership = match spec
        .project_name
        .as_deref()
        .map(str::trim)
        .filter(|s| s.len() >= 2)
    {
        None => FieldMatchState::Unavailable("待恢复任务未记录所属项目名".to_string()),
        Some(target_proj) => {
            let p_l = target_proj.to_ascii_lowercase();
            let cwd_folder = spec
                .cwd
                .as_deref()
                .and_then(|c| c.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next())
                .map(|s| s.to_ascii_lowercase())
                .filter(|s| s.len() >= 2);
            let matches_target = |text_l: &str| {
                text_l.contains(&p_l) || cwd_folder.as_deref().is_some_and(|f| text_l.contains(f))
            };

            if let Some(obs_proj) = &observed_project {
                if matches_target(&obs_proj.to_ascii_lowercase()) {
                    FieldMatchState::Matched(format!(
                        "当前项目 `{obs_proj}` 匹配目标项目 `{target_proj}`"
                    ))
                } else if main_lower.contains(&p_l) {
                    FieldMatchState::Matched(format!("主会话上下文包含目标项目 `{target_proj}`"))
                } else {
                    FieldMatchState::Mismatched(format!(
                        "当前页面所属项目 `{obs_proj}` 与目标项目 `{target_proj}` 不一致"
                    ))
                }
            } else if matches_target(&main_lower) {
                FieldMatchState::Matched(format!("主会话区命中项目/目录 `{target_proj}`"))
            } else if let Some(cwd_full) = spec.cwd.as_deref().filter(|s| s.len() >= 4) {
                if main_lower.contains(&cwd_full.to_ascii_lowercase()) {
                    FieldMatchState::Matched(format!("主会话区命中工作目录 `{cwd_full}`"))
                } else {
                    FieldMatchState::Unavailable(
                        "当前主会话区未直接展示所属项目名或工作目录".to_string(),
                    )
                }
            } else {
                FieldMatchState::Unavailable("当前主会话区未直接展示所属项目名".to_string())
            }
        }
    };

    // 4. 历史任务消息指纹 / 关键词四态核验（严格只在主会话内容区校验，排除左侧历史栏干扰）
    let mut fp_candidates: Vec<&str> = spec
        .message_fingerprints
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| s.chars().count() >= 4)
        .collect();
    for kw in &spec.keywords {
        let k = kw.trim();
        if k.chars().count() >= 3
            && !is_synthetic_placeholder_title(k)
            && !fp_candidates.contains(&k)
        {
            fp_candidates.push(k);
        }
    }
    let message_fingerprint = if fp_candidates.is_empty() {
        FieldMatchState::Unavailable("待恢复任务未保存历史消息指纹".to_string())
    } else {
        let hits: Vec<&str> = fp_candidates
            .iter()
            .copied()
            .filter(|fp| main_lower.contains(&fp.to_ascii_lowercase()))
            .collect();
        if !hits.is_empty() {
            FieldMatchState::Matched(format!(
                "主会话消息区命中指纹: {:?}",
                &hits[..hits.len().min(3)]
            ))
        } else if !main_corpus.trim().is_empty() && main_nodes.len() >= 4 {
            // 若主会话区已有较多消息文本但完全未命中任何指纹，也不直接当成强冲突（可能长对话已滚动出视口），
            // 仅当标题和项目均未命中时记为 UNAVAILABLE/MISMATCHED 辅助判断
            let in_full = fp_candidates
                .iter()
                .any(|fp| full_lower.contains(&fp.to_ascii_lowercase()));
            if in_full {
                FieldMatchState::Unavailable(
                    "指纹仅出现在侧边栏，主会话当前视口未命中（可能尚未切换至该会话）".to_string(),
                )
            } else {
                FieldMatchState::Unavailable(
                    "当前主会话视口未检测到历史消息指纹（可能已滚动或处于其他会话）".to_string(),
                )
            }
        } else {
            FieldMatchState::Unavailable("主会话消息区域文本不可读".to_string())
        }
    };

    // 5. 严格综合判定：绝不允许评分覆盖冲突，绝不允许仅靠单一标题匹配就发送！
    let verdict = if thread_id.is_mismatched() {
        VerificationVerdict::Mismatched {
            reason: thread_id.detail().to_string(),
        }
    } else if session_title.is_mismatched() {
        VerificationVerdict::Mismatched {
            reason: session_title.detail().to_string(),
        }
    } else if project_membership.is_mismatched() {
        VerificationVerdict::Mismatched {
            reason: project_membership.detail().to_string(),
        }
    } else if session_title.is_ambiguous() || project_membership.is_ambiguous() {
        VerificationVerdict::Ambiguous {
            reason: if session_title.is_ambiguous() {
                session_title.detail().to_string()
            } else {
                project_membership.detail().to_string()
            },
        }
    } else if thread_id.is_matched() {
        VerificationVerdict::Verified {
            evidence: format!("精确命中 Thread ID: {}", thread_id.detail()),
        }
    } else {
        // Thread ID 为 UNAVAILABLE：必须至少 2 项独立可靠信息同时 MATCHED（绝不单凭标题相同发送！）
        let mut positive_evidences = Vec::new();
        if session_title.is_matched() {
            positive_evidences.push(format!("标题[{}]", session_title.detail()));
        }
        if project_membership.is_matched() {
            positive_evidences.push(format!("项目[{}]", project_membership.detail()));
        }
        if message_fingerprint.is_matched() {
            positive_evidences.push(format!("消息指纹[{}]", message_fingerprint.detail()));
        }

        if positive_evidences.len() >= 2 {
            VerificationVerdict::Verified {
                evidence: format!(
                    "Thread ID 未暴露，但多字段交叉核验通过 ({} 项): {}",
                    positive_evidences.len(),
                    positive_evidences.join(" + ")
                ),
            }
        } else if spec.manual_binding_confirmed && session_title.is_matched() {
            VerificationVerdict::Verified {
                evidence: format!(
                    "用户已手动确认绑定该会话且当前标题精确匹配: {}",
                    session_title.detail()
                ),
            }
        } else {
            VerificationVerdict::InsufficientEvidence {
                reason: format!(
                    "独立匹配项不足（当前仅 {} 项：{}；ThreadID={}，标题={}，项目={}，消息指纹={}），禁止仅凭单一弱线索发送",
                    positive_evidences.len(),
                    if positive_evidences.is_empty() {
                        "无".to_string()
                    } else {
                        positive_evidences.join(" + ")
                    },
                    thread_id.code(),
                    session_title.code(),
                    project_membership.code(),
                    message_fingerprint.code(),
                ),
            }
        }
    };

    SessionVerificationReport {
        hwnd: window.hwnd,
        window_title: window.window_title.clone(),
        app_identity,
        thread_id,
        session_title,
        project_membership,
        message_fingerprint,
        observed_current_title,
        observed_project,
        thread_id_exposed,
        verdict,
    }
}

fn capture_active_session_common(window: &UiaWindowSnapshot, _tag: &str) -> ActiveSessionCapture {
    let (sidebar, main) = partition_sidebar_and_main(window);
    let current_session_title = detect_current_active_session_title(window, &sidebar, &main);
    let project_hint = detect_current_project_hint(window, &sidebar, &main);
    let insp = inspect_chat_ui_common(window, _tag);

    let mut fingerprints = Vec::new();
    for n in &main {
        if n.is_offscreen {
            continue;
        }
        if matches!(
            n.control_type,
            UiaControlType::Text | UiaControlType::Document
        ) {
            let txt = n.name.trim();
            let chars = txt.chars().count();
            if (6..=48).contains(&chars)
                && !is_generic_chrome_label(txt)
                && !contains_quota_notice(txt)
                && !fingerprints
                    .iter()
                    .any(|x: &String| x.eq_ignore_ascii_case(txt))
            {
                fingerprints.push(txt.to_string());
                if fingerprints.len() >= 4 {
                    break;
                }
            }
        }
    }

    ActiveSessionCapture {
        hwnd: window.hwnd,
        process_name: window.process_name.clone(),
        executable_path: window.executable_path.clone(),
        package_family_name: window.package_family_name.clone(),
        window_title: window.window_title.clone(),
        current_session_title,
        project_hint,
        message_fingerprints: fingerprints,
        is_generating: insp.is_generating,
    }
}

// =============================================================================
// 主动会话搜索与切换 (`SEARCHING_TARGET_SESSION` -> `SWITCHING_TARGET_SESSION`)
// =============================================================================

fn search_and_switch_common(
    backend: &dyn UiaBackend,
    window: &UiaWindowSnapshot,
    spec: &TargetSessionSpec,
    client: ResumeClientKind,
) -> NavigationOutcome {
    let Some(target_title) = spec.effective_real_title() else {
        return NavigationOutcome::NotFound {
            candidates_checked: 0,
            reason: "待恢复任务缺少真实会话标题，无法在左侧栏或搜索框中定位（请手动绑定当前会话）"
                .to_string(),
        };
    };

    // 0. 若窗口最小化，先恢复可访问状态并重新抓取 UIA 树
    let mut current_win = window.clone();
    if current_win.is_minimized {
        if let Err(err) = backend.ensure_window_accessible(current_win.hwnd) {
            return NavigationOutcome::Failed {
                reason: format!("恢复最小化窗口失败: {err}"),
            };
        }
        if let Some(refreshed) = reload_window_by_hwnd(backend, client, current_win.hwnd) {
            current_win = refreshed;
        }
    }

    // 1. 若左侧边栏疑似折叠（未发现侧边栏会话列表节点），尝试通过 UIA Invoke 展开侧边栏
    let mut sidebar_items = extract_sidebar_session_nodes(&current_win);
    if sidebar_items.is_empty() {
        if let Some(toggle_btn) = find_sidebar_toggle_button(&current_win) {
            if backend.invoke_button(current_win.hwnd, &toggle_btn).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(350));
                if let Some(refreshed) = reload_window_by_hwnd(backend, client, current_win.hwnd) {
                    current_win = refreshed;
                    sidebar_items = extract_sidebar_session_nodes(&current_win);
                }
            }
        }
    }

    // 2. 若目标属于某个项目且该项目在左侧栏处于折叠态，优先通过 ExpandCollapsePattern/Invoke 展开目标项目
    if let Some(proj_name) = spec
        .project_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(proj_node) = find_collapsed_project_node(&current_win, proj_name) {
            if backend.expand_node(current_win.hwnd, &proj_node).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(350));
                if let Some(refreshed) = reload_window_by_hwnd(backend, client, current_win.hwnd) {
                    current_win = refreshed;
                    sidebar_items = extract_sidebar_session_nodes(&current_win);
                }
            }
        }
    }

    // 3. 在当前可见侧边栏/项目列表中匹配目标会话（结合所属项目消歧相似标题）
    let checked_direct = sidebar_items.len();
    match pick_unambiguous_sidebar_candidate(
        &current_win,
        &sidebar_items,
        target_title,
        spec.project_name.as_deref(),
    ) {
        CandidatePick::Single(node) => {
            return invoke_switch_candidate(backend, current_win.hwnd, &node, 1);
        }
        CandidatePick::Ambiguous(labels) => {
            return NavigationOutcome::Ambiguous {
                count: labels.len(),
                labels: labels.clone(),
                reason: format!(
                    "在左侧会话列表中发现 {} 个相似/同名候选会话 {:?} 且无法通过所属项目唯一区分，禁止随意点击",
                    labels.len(),
                    labels
                ),
            };
        }
        CandidatePick::None => {}
    }

    // 4. 侧边栏直接列表未找到（可能处于更早历史需要搜索）：使用侧边栏会话搜索框定位
    if let Some(search_box) = current_win
        .nodes
        .iter()
        .find(|n| is_search_input_node(n) && n.is_visible_and_enabled())
    {
        if backend
            .enter_search_query(current_win.hwnd, search_box, target_title)
            .is_ok()
        {
            std::thread::sleep(std::time::Duration::from_millis(450));
            if let Some(refreshed) = reload_window_by_hwnd(backend, client, current_win.hwnd) {
                current_win = refreshed;
                let searched_items = extract_sidebar_session_nodes(&current_win);
                match pick_unambiguous_sidebar_candidate(
                    &current_win,
                    &searched_items,
                    target_title,
                    spec.project_name.as_deref(),
                ) {
                    CandidatePick::Single(node) => {
                        return invoke_switch_candidate(backend, current_win.hwnd, &node, 1);
                    }
                    CandidatePick::Ambiguous(labels) => {
                        return NavigationOutcome::Ambiguous {
                            count: labels.len(),
                            labels: labels.clone(),
                            reason: format!(
                                "搜索 `{target_title}` 后返回 {} 个无法区分的候选会话 {:?}，禁止盲目切换",
                                labels.len(),
                                labels
                            ),
                        };
                    }
                    CandidatePick::None => {
                        return NavigationOutcome::NotFound {
                            candidates_checked: checked_direct + searched_items.len(),
                            reason: format!(
                                "已在侧边栏（{checked_direct} 项）和搜索结果（{} 项）中查找 `{target_title}`，均未找到可唯一确认的目标会话",
                                searched_items.len()
                            ),
                        };
                    }
                }
            }
        }
    }

    NavigationOutcome::NotFound {
        candidates_checked: checked_direct,
        reason: format!(
            "已检查侧边栏 {checked_direct} 个候选会话节点，未找到与 `{target_title}` 匹配的条目（将保留原待恢复任务并等待复查或用户绑定）"
        ),
    }
}

enum CandidatePick {
    Single(UiaNodeInfo),
    Ambiguous(Vec<String>),
    None,
}

fn pick_unambiguous_sidebar_candidate(
    window: &UiaWindowSnapshot,
    items: &[UiaNodeInfo],
    target_title: &str,
    target_project: Option<&str>,
) -> CandidatePick {
    let t_norm = normalize_match_text(target_title);
    if t_norm.is_empty() {
        return CandidatePick::None;
    }

    // 优先精确/规范化匹配，其次包含匹配
    let exact: Vec<&UiaNodeInfo> = items
        .iter()
        .filter(|n| normalize_match_text(&n.name) == t_norm)
        .collect();
    let matched: Vec<&UiaNodeInfo> = if !exact.is_empty() {
        exact
    } else {
        items
            .iter()
            .filter(|n| text_matches_title(&n.name, &t_norm))
            .collect()
    };

    if matched.is_empty() {
        return CandidatePick::None;
    }
    if matched.len() == 1 {
        return CandidatePick::Single(matched[0].clone());
    }

    // 多候选存在相似/相同标题时，尝试结合所属项目归属进行严格消歧（绝不盲选第一个！）
    if let Some(proj) = target_project.map(str::trim).filter(|s| !s.is_empty()) {
        let proj_l = proj.to_ascii_lowercase();
        let by_proj: Vec<&UiaNodeInfo> = matched
            .iter()
            .copied()
            .filter(|cand| candidate_belongs_to_project(window, cand, &proj_l))
            .collect();
        if by_proj.len() == 1 {
            return CandidatePick::Single(by_proj[0].clone());
        }
    }

    let labels: Vec<String> = matched
        .iter()
        .map(|n| n.name.trim().to_string())
        .take(5)
        .collect();
    CandidatePick::Ambiguous(labels)
}

/// 判断侧边栏某个候选会话节点是否归属于指定项目分组（通过父路径或上方最近的项目分组头判断）。
fn candidate_belongs_to_project(
    window: &UiaWindowSnapshot,
    cand: &UiaNodeInfo,
    proj_lower: &str,
) -> bool {
    // 1. 节点自身文本或 automation_id 直接包含项目名
    if cand.name.to_ascii_lowercase().contains(proj_lower)
        || cand.automation_id.to_ascii_lowercase().contains(proj_lower)
    {
        return true;
    }
    // 2. 在节点遍历序中向上寻找最近的分组头/TreeItem/Group 节点是否匹配目标项目
    let Some(pos) = window.nodes.iter().position(|n| n.node_id == cand.node_id) else {
        return false;
    };
    for prev in window.nodes[..pos].iter().rev() {
        // 遇到祖先节点或同侧边栏内更浅深度的分组标题
        if prev.depth < cand.depth
            && matches!(
                prev.control_type,
                UiaControlType::Group
                    | UiaControlType::TreeItem
                    | UiaControlType::List
                    | UiaControlType::Button
                    | UiaControlType::Text
            )
            && !prev.name.trim().is_empty()
        {
            if prev.name.to_ascii_lowercase().contains(proj_lower) {
                return true;
            }
            // 若已明确遇到另一个不相关的项目头（且是 TreeItem/Group），停止继续向上穿透
            if matches!(
                prev.control_type,
                UiaControlType::TreeItem | UiaControlType::Group
            ) && !is_generic_chrome_label(&prev.name)
            {
                return false;
            }
        }
    }
    false
}

fn invoke_switch_candidate(
    backend: &dyn UiaBackend,
    hwnd: isize,
    node: &UiaNodeInfo,
    candidates_found: usize,
) -> NavigationOutcome {
    match backend.select_or_invoke_node(hwnd, node) {
        Ok(method) => NavigationOutcome::Switched {
            candidate_label: node.name.trim().to_string(),
            method,
            candidates_found,
        },
        Err(err) => NavigationOutcome::Failed {
            reason: format!("切换到目标会话 `{}` 失败: {err}", node.name.trim()),
        },
    }
}

fn reload_window_by_hwnd(
    backend: &dyn UiaBackend,
    client: ResumeClientKind,
    hwnd: isize,
) -> Option<UiaWindowSnapshot> {
    backend
        .inspect_app_windows(client)
        .ok()?
        .into_iter()
        .find(|w| w.hwnd == hwnd)
}

// =============================================================================
// 区域划分与控件语义识别辅助函数
// =============================================================================

/// 使用控件几何边界区分“左侧边栏”与“右侧主活动会话区”；若无有效几何信息（如精简 Mock），
/// 则按控件语义角色区分（ListItem/TreeItem 归入侧边栏，其余归入主会话区）。
fn partition_sidebar_and_main(
    window: &UiaWindowSnapshot,
) -> (Vec<&UiaNodeInfo>, Vec<&UiaNodeInfo>) {
    let win_valid = window.bounds.is_valid() && window.bounds.width() >= 400;
    let split_x = window.bounds.left + (window.bounds.width() * 32) / 100;

    let mut sidebar = Vec::new();
    let mut main = Vec::new();

    for n in &window.nodes {
        if n.depth == 0 || n.is_offscreen {
            continue;
        }
        let in_sidebar = if win_valid && n.bounds.is_valid() {
            n.bounds.right <= split_x + 24 && n.bounds.left < split_x
        } else {
            matches!(
                n.control_type,
                UiaControlType::ListItem | UiaControlType::TreeItem
            ) || n.aria_role.eq_ignore_ascii_case("navigation")
                || n.aria_role.eq_ignore_ascii_case("treeitem")
                || n.aria_role.eq_ignore_ascii_case("option")
        };
        if in_sidebar {
            sidebar.push(n);
        } else {
            main.push(n);
        }
    }

    // 兜底：若主区域过空（例如窄窗口），将非列表项也纳入主区域避免漏读
    if main.is_empty() {
        for n in &window.nodes {
            if n.depth > 0 && !n.is_offscreen {
                main.push(n);
            }
        }
    }
    (sidebar, main)
}

fn extract_sidebar_session_nodes(window: &UiaWindowSnapshot) -> Vec<UiaNodeInfo> {
    let (sidebar, _) = partition_sidebar_and_main(window);
    sidebar
        .into_iter()
        .filter(|n| {
            matches!(
                n.control_type,
                UiaControlType::ListItem
                    | UiaControlType::TreeItem
                    | UiaControlType::Button
                    | UiaControlType::Hyperlink
                    | UiaControlType::TabItem
            ) && n.is_enabled
                && !n.name.trim().is_empty()
                && n.name.trim().chars().count() >= 2
                && !is_generic_chrome_label(&n.name)
                && !is_sidebar_toggle_label(&n.name)
        })
        .cloned()
        .collect()
}

fn find_sidebar_toggle_button(window: &UiaWindowSnapshot) -> Option<UiaNodeInfo> {
    window
        .nodes
        .iter()
        .find(|n| {
            n.control_type == UiaControlType::Button
                && n.is_visible_and_enabled()
                && is_sidebar_toggle_label(&n.name)
        })
        .cloned()
}

fn find_collapsed_project_node(window: &UiaWindowSnapshot, proj_name: &str) -> Option<UiaNodeInfo> {
    let p_l = proj_name.to_ascii_lowercase();
    let (sidebar, _) = partition_sidebar_and_main(window);
    sidebar
        .into_iter()
        .find(|n| {
            n.is_enabled
                && n.name.to_ascii_lowercase().contains(&p_l)
                && (n.is_expanded == Some(false)
                    || (n.has_expand_collapse && n.is_expanded != Some(true)))
        })
        .cloned()
}

fn detect_current_active_session_title(
    window: &UiaWindowSnapshot,
    sidebar: &[&UiaNodeInfo],
    main: &[&UiaNodeInfo],
) -> Option<String> {
    // 1. 优先读取 Antigravity 面包屑中权威的 `Conversation: <Title>` 按钮
    if let Some(conv_btn) = window.nodes.iter().find(|n| {
        !n.is_offscreen
            && n.control_type == UiaControlType::Button
            && n.name.trim().starts_with("Conversation:")
    }) {
        let title = conv_btn
            .name
            .trim()
            .strip_prefix("Conversation:")
            .unwrap_or("")
            .trim();
        if !title.is_empty() && !is_generic_chrome_label(title) {
            return Some(title.to_string());
        }
    }

    // 2. 其次读取侧边栏中被明确标记为 `is_selected == true` 的会话项
    if let Some(sel) = sidebar
        .iter()
        .find(|n| n.is_selected && !n.name.trim().is_empty() && !is_generic_chrome_label(&n.name))
    {
        return Some(sel.name.trim().to_string());
    }

    // 3. 读取 Chromium `Document` (`RootWebArea`) 的真实标题（Codex Desktop 直接暴露对话标题；
    //    Antigravity 格式为 `<Title> - <Project> - Antigravity`）
    if let Some(doc) = window.nodes.iter().find(|n| {
        !n.is_offscreen
            && n.control_type == UiaControlType::Document
            && n.automation_id == "RootWebArea"
            && !n.name.trim().is_empty()
            && !is_generic_chrome_label(&n.name)
    }) {
        let raw = doc.name.trim();
        let cleaned = if let Some(prefix) = raw.strip_suffix(" - Antigravity") {
            let parts: Vec<&str> = prefix.split(" - ").collect();
            if parts.len() >= 2 {
                parts[..parts.len() - 1].join(" - ")
            } else {
                prefix.to_string()
            }
        } else {
            raw.to_string()
        };
        let cleaned = cleaned.trim();
        if !cleaned.is_empty() && !is_generic_chrome_label(cleaned) {
            return Some(cleaned.to_string());
        }
    }

    // 4. 再次读取主会话区顶部的 heading / 选中 TabItem
    if let Some(hdr) = main.iter().find(|n| {
        !n.is_offscreen
            && (n.aria_role.eq_ignore_ascii_case("heading")
                || (n.control_type == UiaControlType::TabItem && n.is_selected))
            && !n.name.trim().is_empty()
            && !is_generic_chrome_label(&n.name)
            && !contains_quota_notice(&n.name)
            && n.name.trim().chars().count() <= 100
    }) {
        return Some(hdr.name.trim().to_string());
    }

    // 5. 再次读取主会话区最上方（top 最小）的非通用文本节点
    let top_text = main
        .iter()
        .filter(|n| {
            !n.is_offscreen
                && matches!(n.control_type, UiaControlType::Text)
                && n.name.trim().chars().count() >= 3
                && n.name.trim().chars().count() <= 80
                && !is_generic_chrome_label(&n.name)
                && !contains_quota_notice(&n.name)
        })
        .min_by_key(|n| {
            if n.bounds.is_valid() {
                n.bounds.top
            } else {
                i32::MAX
            }
        });

    if let Some(t) = top_text {
        return Some(t.name.trim().to_string());
    }

    // 6. 若顶层窗口标题不是通用 `ChatGPT` / `Codex`（例如 Antigravity 窗口标题常包含当前工作区与会话名），可作为最后参考
    let wt = window.window_title.trim();
    if !wt.is_empty() && !is_generic_chrome_label(wt) {
        return Some(wt.to_string());
    }
    None
}

fn detect_current_project_hint(
    window: &UiaWindowSnapshot,
    sidebar: &[&UiaNodeInfo],
    main: &[&UiaNodeInfo],
) -> Option<String> {
    // 1. 优先识别 Antigravity 面包屑中的 `Project: <Project>` 链接
    if let Some(proj_link) = window.nodes.iter().find(|n| {
        !n.is_offscreen
            && n.control_type == UiaControlType::Hyperlink
            && n.name.trim().starts_with("Project:")
    }) {
        let proj = proj_link
            .name
            .trim()
            .strip_prefix("Project:")
            .unwrap_or("")
            .trim();
        if !proj.is_empty() {
            return Some(proj.to_string());
        }
    }

    // 2. 若侧边栏有选中项且其父分组有项目名称，优先提取
    if let Some(sel) = sidebar.iter().find(|n| n.is_selected) {
        if let Some(pos) = window.nodes.iter().position(|n| n.node_id == sel.node_id) {
            for prev in window.nodes[..pos].iter().rev() {
                if prev.depth < sel.depth
                    && matches!(
                        prev.control_type,
                        UiaControlType::TreeItem | UiaControlType::Group
                    )
                    && !prev.name.trim().is_empty()
                    && !is_generic_chrome_label(&prev.name)
                {
                    return Some(prev.name.trim().to_string());
                }
            }
        }
    }
    // 3. 检查主会话区是否直接出现类似路径/项目徽章
    for n in main {
        let t = n.name.trim();
        if (t.contains(":\\") || t.contains(":/")) && t.len() <= 120 {
            return Some(t.to_string());
        }
    }
    None
}

fn collect_nodes_text(nodes: &[&UiaNodeInfo]) -> String {
    let mut parts = Vec::with_capacity(nodes.len());
    for n in nodes {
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

fn normalize_match_text(s: &str) -> String {
    let mut out = s.trim().to_ascii_lowercase();
    for prefix in [
        "codex · ",
        "codex - ",
        "codex — ",
        "antigravity · ",
        "antigravity - ",
        "antigravity — ",
        "session: ",
    ] {
        if let Some(rest) = out.strip_prefix(prefix) {
            out = rest.trim().to_string();
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn text_matches_title(candidate: &str, target_norm: &str) -> bool {
    if target_norm.is_empty() {
        return false;
    }
    let c_norm = normalize_match_text(candidate);
    if c_norm.is_empty() {
        return false;
    }
    c_norm == target_norm
        || c_norm.contains(target_norm)
        || (c_norm.chars().count() >= 6 && target_norm.contains(&c_norm))
}

/// 仅从短身份标签（<= 64 字符）或明确包含会话 URL/前缀的节点值中提取暴露的 Thread UUID，
/// 避免把聊天长消息正文里的偶然 UUID 误判为 Thread ID 冲突。
fn extract_exposed_thread_uuids(main_nodes: &[&UiaNodeInfo]) -> Vec<String> {
    let mut out = Vec::new();
    for n in main_nodes {
        if n.is_offscreen {
            continue;
        }
        let name_trim = n.name.trim();
        if !name_trim.is_empty() && name_trim.chars().count() <= 64 {
            let nl = name_trim.to_ascii_lowercase();
            let is_direct_uuid = name_trim.len() == 36
                && name_trim.as_bytes()[8] == b'-'
                && name_trim.as_bytes()[13] == b'-'
                && name_trim.as_bytes()[18] == b'-'
                && name_trim.as_bytes()[23] == b'-';
            let has_id_marker = nl.contains("thread")
                || nl.contains("session")
                || nl.contains("conversation")
                || nl.contains("id:")
                || nl.contains("id ");
            if is_direct_uuid || has_id_marker {
                for u in extract_uuid_tokens(name_trim) {
                    if !out.contains(&u) {
                        out.push(u);
                    }
                }
            }
        }
        if let Some(val) = n.value.as_deref() {
            let vl = val.to_ascii_lowercase();
            if vl.contains("/c/")
                || vl.contains("/thread/")
                || vl.contains("/conversation/")
                || vl.contains("thread_id")
                || vl.contains("conversation_id")
            {
                for u in extract_uuid_tokens(val) {
                    if !out.contains(&u) {
                        out.push(u);
                    }
                }
            }
        }
    }
    out
}

fn is_blank_editor_text(s: &str) -> bool {
    s.chars().all(|c| {
        c.is_whitespace() || matches!(c, '\r' | '\n' | '\u{200B}' | '\u{FEFF}' | '\u{00A0}')
    })
}

fn extract_uuid_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for tok in text.split(|c: char| !c.is_ascii_hexdigit() && c != '-') {
        if tok.len() == 36
            && tok.as_bytes()[8] == b'-'
            && tok.as_bytes()[13] == b'-'
            && tok.as_bytes()[18] == b'-'
            && tok.as_bytes()[23] == b'-'
        {
            out.push(tok.to_ascii_lowercase());
        }
    }
    out
}

fn is_generic_chrome_label(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    GENERIC_CHROME_TITLES.iter().any(|g| lower == *g)
}

fn is_sidebar_toggle_label(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    SIDEBAR_TOGGLE_LABELS.iter().any(|k| lower.contains(k))
}

fn inspect_chat_ui_common(window: &UiaWindowSnapshot, app_tag: &str) -> UiSessionInspection {
    let (_, main_nodes) = partition_sidebar_and_main(window);

    let stop_btn = main_nodes
        .iter()
        .copied()
        .find(|n| is_stop_button_node(n) && n.is_visible_and_enabled())
        .cloned();

    let streaming_text = main_nodes.iter().any(|n| {
        !n.is_offscreen
            && matches!(n.control_type, UiaControlType::Text | UiaControlType::Group)
            && is_generating_status_text(&n.name)
    });

    let quota_node = main_nodes.iter().copied().find(|n| {
        !n.is_offscreen
            && (contains_quota_notice(&n.name)
                || n.value.as_deref().is_some_and(contains_quota_notice))
    });

    let continue_button = main_nodes
        .iter()
        .copied()
        .find(|n| is_continue_button_node(n) && n.is_visible_and_enabled())
        .cloned();

    let send_button = main_nodes
        .iter()
        .copied()
        .find(|n| is_send_button_node(n) && !n.is_offscreen)
        .cloned();

    let is_generating =
        stop_btn.is_some() || (streaming_text && send_button.is_none() && quota_node.is_none());

    let input_box = main_nodes
        .iter()
        .rev()
        .copied()
        .find(|n| is_chat_input_node(n) && !n.is_offscreen)
        .cloned();

    let (input_box_text, input_box_text_known) = match &input_box {
        Some(inp) => match &inp.value {
            Some(v) => (Some(v.clone()), true),
            None => (None, false),
        },
        None => (None, false),
    };

    let mut hasher = DefaultHasher::new();
    for n in &main_nodes {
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
                    .map(is_blank_editor_text)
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

/// 严格按优先级执行单次 UIA 续跑动作（尊重用户操作防干扰）：
/// 1. 优先直接通过 UIA `InvokePattern` 点击可见、Enabled 的 Continue/Retry 按钮（无需模拟全局键盘）；
/// 2. 无按钮且需输入框回退时：若用户当前正在操作桌面 -> 延后执行 (`DeferredUserActive`)；
///    否则核验输入框为空且非生成中后，执行受控输入与提交。
pub fn execute_uia_resume_action(
    backend: &dyn UiaBackend,
    window: &UiaWindowSnapshot,
    inspection: &UiSessionInspection,
) -> UiaActionResult {
    execute_uia_resume_action_with_options(backend, window, inspection, false)
}

/// 可选跳过 2 秒键鼠空闲防干扰检查的 UIA 续跑动作入口（仅用于用户主动点击「立即尝试恢复」）。
pub fn execute_uia_resume_action_with_options(
    backend: &dyn UiaBackend,
    window: &UiaWindowSnapshot,
    inspection: &UiSessionInspection,
    skip_user_idle_check: bool,
) -> UiaActionResult {
    if inspection.is_generating {
        return UiaActionResult::Aborted {
            reason: "目标会话当前正在生成中，无需重复触发".to_string(),
            needs_manual: false,
        };
    }

    // 优先级 1：直接 UIA InvokePattern 点击继续/重试按钮（不抢占全局剪贴板与键盘输入）
    if let Some(btn) = &inspection.continue_button {
        if btn.is_visible_and_enabled() && (btn.has_invoke || btn.has_legacy) {
            if window.is_minimized {
                if let Err(err) = backend.ensure_window_accessible(window.hwnd) {
                    return UiaActionResult::Failed {
                        reason: format!("无法恢复最小化目标窗口: {err}"),
                    };
                }
            }
            return match backend.invoke_button(window.hwnd, btn) {
                Ok(method) => UiaActionResult::InvokedButton {
                    button_name: btn.name.clone(),
                    method,
                },
                Err(err) => UiaActionResult::Failed { reason: err },
            };
        }
    }

    // 优先级 2：输入框回退机制（需聚焦和发送 Enter，自动模式下必须先检查用户是否正在交互以防干扰！）
    if !skip_user_idle_check && backend.is_user_actively_interacting() {
        return UiaActionResult::DeferredUserActive {
            reason: "检测到用户正在进行桌面键鼠操作，为防抢占焦点已延后执行自动输入".to_string(),
        };
    }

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
        if !is_blank_editor_text(existing) {
            return UiaActionResult::Aborted {
                reason:
                    "检测到输入框中已有未发送内容，为避免覆盖用户输入已放弃自动续跑，请人工处理"
                        .to_string(),
                needs_manual: true,
            };
        }
    }

    if let Err(err) = backend.ensure_window_accessible(window.hwnd) {
        return UiaActionResult::Failed {
            reason: format!("无法将目标窗口置为可访问状态: {err}"),
        };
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
    let before_input_enabled = before.input_box.as_ref().is_some_and(|n| n.is_enabled);
    let after_input_disabled = after.input_box.as_ref().is_some_and(|n| !n.is_enabled);
    if before_input_enabled && after_input_disabled {
        return Some("输入框已切换为生成锁定状态".to_string());
    }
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
    if name.is_empty() || name.len() > 40 || is_approval_or_dangerous_button(&name) {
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
    if n.class_name
        .to_ascii_lowercase()
        .contains("agy-stop-button")
    {
        return true;
    }
    let name = n.name.trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > 40 {
        return false;
    }
    if name == "stop" || name == "停止" || name == "cancel (ctrl+d)" {
        return true;
    }
    STOP_BUTTON_LABELS
        .iter()
        .filter(|&&lbl| lbl != "stop" && lbl != "停止")
        .any(|lbl| name == *lbl || name.contains(lbl))
}

fn is_send_button_node(n: &UiaNodeInfo) -> bool {
    if n.control_type != UiaControlType::Button {
        return false;
    }
    let name = n.name.trim().to_ascii_lowercase();
    if name.is_empty()
        || name.len() > 32
        || name.contains("feedback")
        || name.contains("反馈")
        || name.contains("email")
    {
        return false;
    }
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
    if lower.is_empty() || lower.chars().count() > 24 {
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
    .any(|kw| lower == *kw || lower.starts_with(kw))
}

fn contains_quota_notice(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    QUOTA_NOTICE_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn is_search_input_node(n: &UiaNodeInfo) -> bool {
    let is_edit = matches!(n.control_type, UiaControlType::Edit)
        || n.aria_role.eq_ignore_ascii_case("searchbox");
    if !is_edit {
        return false;
    }
    let lower_name = n.name.to_ascii_lowercase();
    let lower_id = n.automation_id.to_ascii_lowercase();
    ["search", "filter", "find", "搜索", "查找", "筛选"]
        .iter()
        .any(|kw| lower_name.contains(kw) || lower_id.contains(kw))
}

/// 排除附着在目标进程上的输入法浮窗、提示条、系统消息窗等非应用主窗口（如搜狗输入法 `SoPY_Status`）。
fn is_non_app_helper_window(window: &UiaWindowSnapshot) -> bool {
    let cls_l = window.class_name.trim().to_ascii_lowercase();
    if cls_l.starts_with("sopy_")
        || cls_l == "ime"
        || cls_l.contains("msctfime")
        || cls_l == "default ime"
        || cls_l == "cicerouiwndframe"
        || cls_l == "tooltips_class32"
        || cls_l == "chrome_systemmessagewindow"
        || cls_l == "gdi+ hook window class"
    {
        return true;
    }
    if window.window_title.trim().is_empty()
        && !cls_l.contains("chrome_widgetwin")
        && !window.accessibility_tree_exposed
        && window.nodes.len() <= 2
    {
        return true;
    }
    false
}

fn is_chat_input_node(n: &UiaNodeInfo) -> bool {
    if is_search_input_node(n) {
        return false;
    }
    let lower_name = n.name.to_ascii_lowercase();
    let lower_id = n.automation_id.to_ascii_lowercase();
    for exclude in ["password", "pin", "密码"] {
        if lower_name.contains(exclude) || lower_id.contains(exclude) {
            return false;
        }
    }
    match n.control_type {
        UiaControlType::Edit => true,
        UiaControlType::Document | UiaControlType::Custom => {
            n.aria_role.eq_ignore_ascii_case("textbox")
        }
        UiaControlType::ComboBox => {
            for exclude in [
                "search",
                "filter",
                "find",
                "model",
                "permission",
                "搜索",
                "模型",
                "权限",
            ] {
                if lower_name.contains(exclude) || lower_id.contains(exclude) {
                    return false;
                }
            }
            n.has_text
                || (n.has_value && !n.value_read_only)
                || ["message input", "ask anything", "输入", "chat", "prompt"]
                    .iter()
                    .any(|kw| lower_name.contains(kw))
        }
        _ => false,
    }
}
