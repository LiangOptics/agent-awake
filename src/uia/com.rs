//! 纯 Rust 原生 Windows COM UI Automation 绑定（零外部自动化框架，零重型 crate）。
//!
//! 所有接口 GUID 与 vtable 槽位均已对照本机 Windows 11 `UIAutomationCore.dll` 类型库精确校验：
//! - CUIAutomation: {ff48dba4-60ef-4201-aa87-54103eef594e}
//! - IUIAutomation: {30cbe57d-d9d0-452a-ab13-7ac5ac4825ee}
//! - IUIAutomationElement: {d22108aa-8ac5-49a5-837b-37bbb3d7591e}
//! - IUIAutomationElementArray: {14314595-b4bc-4055-95f2-58f2e42c9855}
//! - IUIAutomationTreeWalker: {4042c624-389c-4afc-a630-9df854a541fc}
//! - IUIAutomationInvokePattern: {fb377fbe-8ea6-46d5-9c73-6499642d3059}
//! - IUIAutomationValuePattern: {a94cd8b1-0844-4cd6-9d2d-640537ab39e9}
//! - IUIAutomationExpandCollapsePattern: {619be086-1f4e-4ee4-bafa-210128738730}
//! - IUIAutomationWindowPattern: {0faef453-9208-43ef-bbb2-3b485177864f}
//! - IUIAutomationSelectionItemPattern: {a8efa66a-0fda-421a-9194-38021f3578ea}
//! - IUIAutomationTextPattern: {32eba289-3583-42c9-9c59-3b6d9a1e9b6a}
//! - IUIAutomationTextRange: {a543cc6a-f4ae-494b-8239-c814481187a8}
//! - IUIAutomationScrollItemPattern: {b488300f-d015-4f19-9c29-bb595e3645ef}
//! - IUIAutomationLegacyIAccessiblePattern: {828055ad-355b-4435-86d5-3b51c14a9b1b}

#![cfg(windows)]

use crate::system;
use crate::uia::types::{UiaControlType, UiaNodeInfo, UiaRect, UiaWindowSnapshot};
use std::collections::HashSet;
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows_sys::core::{GUID, HRESULT};
use windows_sys::Win32::Foundation::{CloseHandle, HWND, RECT, S_FALSE, S_OK};
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};

#[link(name = "oleaut32")]
extern "system" {
    fn SysAllocStringLen(psz: *const u16, len: u32) -> *mut u16;
    fn SysStringLen(bstr: *const u16) -> u32;
    fn SysFreeString(bstr: *mut u16);
}

const CLSID_CUI_AUTOMATION: GUID = GUID::from_u128(0xff48dba4_60ef_4201_aa87_54103eef594e);
const IID_IUI_AUTOMATION: GUID = GUID::from_u128(0x30cbe57d_d9d0_452a_ab13_7ac5ac4825ee);
const IID_INVOKE_PATTERN: GUID = GUID::from_u128(0xfb377fbe_8ea6_46d5_9c73_6499642d3059);
const IID_VALUE_PATTERN: GUID = GUID::from_u128(0xa94cd8b1_0844_4cd6_9d2d_640537ab39e9);
const IID_EXPAND_COLLAPSE_PATTERN: GUID = GUID::from_u128(0x619be086_1f4e_4ee4_bafa_210128738730);
const IID_WINDOW_PATTERN: GUID = GUID::from_u128(0x0faef453_9208_43ef_bbb2_3b485177864f);
const IID_SELECTION_ITEM_PATTERN: GUID = GUID::from_u128(0xa8efa66a_0fda_421a_9194_38021f3578ea);
const IID_TEXT_PATTERN: GUID = GUID::from_u128(0x32eba289_3583_42c9_9c59_3b6d9a1e9b6a);
const IID_SCROLL_ITEM_PATTERN: GUID = GUID::from_u128(0xb488300f_d015_4f19_9c29_bb595e3645ef);
const IID_LEGACY_PATTERN: GUID = GUID::from_u128(0x828055ad_355b_4435_86d5_3b51c14a9b1b);

// 标准 Windows UIA Pattern IDs
const UIA_INVOKE_PATTERN_ID: i32 = 10000;
const UIA_VALUE_PATTERN_ID: i32 = 10002;
const UIA_EXPAND_COLLAPSE_PATTERN_ID: i32 = 10005;
const UIA_WINDOW_PATTERN_ID: i32 = 10009;
const UIA_SELECTION_ITEM_PATTERN_ID: i32 = 10010;
const UIA_TEXT_PATTERN_ID: i32 = 10014;
const UIA_SCROLL_ITEM_PATTERN_ID: i32 = 10017;
const UIA_LEGACY_IACCESSIBLE_PATTERN_ID: i32 = 10018;

const TREE_SCOPE_CHILDREN: i32 = 2;
const TREE_SCOPE_DESCENDANTS: i32 = 4;

#[inline]
unsafe fn vtable_slot(obj: *mut c_void, slot: usize) -> *const c_void {
    let vtbl = *(obj as *const *const *const c_void);
    *vtbl.add(slot)
}

unsafe fn com_release(obj: *mut c_void) {
    if !obj.is_null() {
        let f: unsafe extern "system" fn(*mut c_void) -> u32 =
            std::mem::transmute(vtable_slot(obj, 2));
        f(obj);
    }
}

unsafe fn com_query_interface(obj: *mut c_void, iid: &GUID) -> Option<*mut c_void> {
    if obj.is_null() {
        return None;
    }
    let f: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
        std::mem::transmute(vtable_slot(obj, 0));
    let mut out: *mut c_void = std::ptr::null_mut();
    if f(obj, iid as *const GUID, &mut out) >= 0 && !out.is_null() {
        Some(out)
    } else {
        None
    }
}

unsafe fn bstr_to_string_and_free(bstr: *mut u16) -> String {
    if bstr.is_null() {
        return String::new();
    }
    let len = SysStringLen(bstr) as usize;
    let slice = std::slice::from_raw_parts(bstr, len);
    let s = String::from_utf16_lossy(slice);
    SysFreeString(bstr);
    s
}

struct BstrGuard(*mut u16);

impl BstrGuard {
    fn from_str(s: &str) -> Self {
        let utf16: Vec<u16> = s.encode_utf16().collect();
        let ptr = unsafe { SysAllocStringLen(utf16.as_ptr(), utf16.len() as u32) };
        Self(ptr)
    }

    fn as_ptr(&self) -> *mut u16 {
        self.0
    }
}

impl Drop for BstrGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { SysFreeString(self.0) };
        }
    }
}

struct ComPtr(*mut c_void);

impl ComPtr {
    fn new(ptr: *mut c_void) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    fn raw(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        unsafe { com_release(self.0) };
    }
}

/// 独立工作线程内的 MTA COM UIA 会话（退出作用域时自动 `CoUninitialize`）。
pub struct ComUiaSession {
    initialized_com: bool,
    automation: ComPtr,
}

impl ComUiaSession {
    pub fn init() -> Result<Self, String> {
        unsafe {
            let hr = CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32);
            let initialized_com = hr == S_OK || hr == S_FALSE;
            const RPC_E_CHANGED_MODE: HRESULT = -2147417850_i32;
            if hr < 0 && hr != RPC_E_CHANGED_MODE {
                return Err(format!("CoInitializeEx 失败 (HRESULT=0x{:08X})", hr as u32));
            }
            let mut raw: *mut c_void = std::ptr::null_mut();
            let hr2 = CoCreateInstance(
                &CLSID_CUI_AUTOMATION,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IUI_AUTOMATION,
                &mut raw,
            );
            if hr2 < 0 || raw.is_null() {
                if initialized_com {
                    CoUninitialize();
                }
                return Err(format!(
                    "CoCreateInstance(CUIAutomation) 失败 (HRESULT=0x{:08X})",
                    hr2 as u32
                ));
            }
            Ok(Self {
                initialized_com,
                automation: ComPtr(raw),
            })
        }
    }

    fn root_element(&self) -> Result<ComPtr, String> {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(vtable_slot(self.automation.raw(), 5));
            let mut out: *mut c_void = std::ptr::null_mut();
            let hr = f(self.automation.raw(), &mut out);
            if hr < 0 || out.is_null() {
                return Err(format!("GetRootElement 失败 (HRESULT=0x{:08X})", hr as u32));
            }
            Ok(ComPtr(out))
        }
    }

    fn element_from_handle(&self, hwnd: isize) -> Result<ComPtr, String> {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, HWND, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(vtable_slot(self.automation.raw(), 6));
            let mut out: *mut c_void = std::ptr::null_mut();
            let hr = f(self.automation.raw(), hwnd as HWND, &mut out);
            if hr < 0 || out.is_null() {
                return Err(format!(
                    "ElementFromHandle(0x{hwnd:X}) 失败 (HRESULT=0x{:08X})",
                    hr as u32
                ));
            }
            Ok(ComPtr(out))
        }
    }

    fn control_view_walker(&self) -> Result<ComPtr, String> {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(vtable_slot(self.automation.raw(), 14));
            let mut out: *mut c_void = std::ptr::null_mut();
            let hr = f(self.automation.raw(), &mut out);
            if hr < 0 || out.is_null() {
                return Err(format!(
                    "get_ControlViewWalker 失败 (HRESULT=0x{:08X})",
                    hr as u32
                ));
            }
            Ok(ComPtr(out))
        }
    }

    fn create_true_condition(&self) -> Result<ComPtr, String> {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(vtable_slot(self.automation.raw(), 21));
            let mut out: *mut c_void = std::ptr::null_mut();
            let hr = f(self.automation.raw(), &mut out);
            if hr < 0 || out.is_null() {
                return Err(format!(
                    "CreateTrueCondition 失败 (HRESULT=0x{:08X})",
                    hr as u32
                ));
            }
            Ok(ComPtr(out))
        }
    }

    /// 枚举全部匹配粗筛条件的顶层候选窗口（绝不在第一个窗口停止），并采集包族名、进程创建时间与完整 UIA 树。
    pub fn enumerate_windows<F>(
        &self,
        mut candidate_filter: F,
        max_depth: usize,
        max_nodes: usize,
    ) -> Result<Vec<UiaWindowSnapshot>, String>
    where
        F: FnMut(&str, &str, Option<&str>, &str) -> bool,
    {
        let root = self.root_element()?;
        let cond = self.create_true_condition()?;
        let walker = self.control_view_walker()?;
        let children = elem_find_all(&root, TREE_SCOPE_CHILDREN, &cond)?;
        let len = array_len(&children);

        let mut results = Vec::new();
        let mut seen_hwnds: HashSet<isize> = HashSet::new();
        for idx in 0..len {
            let Some(win_elem) = array_get(&children, idx) else {
                continue;
            };
            let hwnd = elem_native_hwnd(&win_elem);
            if hwnd != 0 && !seen_hwnds.insert(hwnd) {
                // Windows 桌面 UIA 对 MSIX/托管窗口偶尔返回重复 HWND，必须去重以免翻倍耗时或误判多窗口歧义
                continue;
            }
            let pid = elem_process_id(&win_elem) as u32;
            if pid == 0 {
                continue;
            }
            let cls = elem_class_name(&win_elem);
            if is_ignored_helper_window_class(&cls) {
                continue;
            }
            let is_minimized = hwnd != 0 && unsafe { IsIconic(hwnd as HWND) != 0 };
            let is_visible = hwnd == 0 || unsafe { IsWindowVisible(hwnd as HWND) != 0 };
            if !is_visible && !is_minimized {
                continue;
            }
            let exe_path = query_process_image_path(pid).unwrap_or_default();
            let proc_name = std::path::Path::new(&exe_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let pkg_family = query_package_family_name(pid);
            let title = elem_name(&win_elem);
            if !candidate_filter(&exe_path, &proc_name, pkg_family.as_deref(), &title) {
                continue;
            }
            let bounds = elem_bounding_rect(&win_elem);
            let proc_ctime = system::process_identity(pid as i32);

            let mut nodes = Vec::new();
            let deadline = Instant::now() + Duration::from_millis(3500);
            walk_subtree(
                &walker, &win_elem, "0", 0, max_depth, max_nodes, deadline, &mut nodes,
            );

            // 若超长对话触发 max_nodes 或 deadline 导致截断，做一次轻量后代兜底扫描，
            // 确保 Document(RootWebArea)、底部聊天输入框（Edit/ComboBox）与常见操作按钮不被遗漏。
            let hit_limit = nodes.len() >= max_nodes || Instant::now() >= deadline;
            let has_editable_input = nodes.iter().any(|n| {
                !n.is_offscreen
                    && matches!(
                        n.control_type,
                        UiaControlType::Edit | UiaControlType::ComboBox
                    )
            });
            let has_root_doc = nodes.iter().any(|n| {
                n.control_type == UiaControlType::Document && n.automation_id == "RootWebArea"
            });
            if hit_limit && (!has_editable_input || !has_root_doc) {
                supplement_truncated_nodes(&win_elem, &cond, &mut nodes);
            }

            let non_chrome_nodes = nodes
                .iter()
                .filter(|n| {
                    n.depth >= 2
                        && matches!(
                            n.control_type,
                            UiaControlType::Document
                                | UiaControlType::ComboBox
                                | UiaControlType::Edit
                                | UiaControlType::Button
                                | UiaControlType::Text
                                | UiaControlType::Group
                                | UiaControlType::List
                                | UiaControlType::ListItem
                                | UiaControlType::Tree
                                | UiaControlType::TreeItem
                                | UiaControlType::Hyperlink
                        )
                })
                .count();
            let accessibility_tree_exposed = non_chrome_nodes >= 3;

            results.push(UiaWindowSnapshot {
                hwnd,
                process_id: pid,
                process_creation_time: proc_ctime,
                process_name: proc_name,
                executable_path: exe_path,
                package_family_name: pkg_family,
                window_title: title,
                class_name: cls,
                bounds,
                is_minimized,
                accessibility_tree_exposed,
                nodes,
            });
        }
        Ok(results)
    }

    /// 若窗口最小化，优先通过 `IUIAutomationWindowPattern::SetWindowVisualState(Normal)` 恢复可见，
    /// 并使用受控前台激活确保背景托盘进程可安全聚焦目标窗口。
    pub fn ensure_window_accessible(&self, hwnd: isize) -> Result<(), String> {
        if hwnd == 0 {
            return Err("目标窗口 HWND 为空".to_string());
        }
        let elem = self.element_from_handle(hwnd)?;
        if let Some(win_pat) = elem_get_pattern(&elem, UIA_WINDOW_PATTERN_ID, &IID_WINDOW_PATTERN) {
            unsafe {
                let get_state: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
                    std::mem::transmute(vtable_slot(win_pat.raw(), 10));
                let mut state: i32 = 0;
                if get_state(win_pat.raw(), &mut state) >= 0 && state == 2 {
                    let set_state: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT =
                        std::mem::transmute(vtable_slot(win_pat.raw(), 5));
                    let _ = set_state(win_pat.raw(), 0);
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
            }
        }
        crate::uia::session::activate_window_foreground(hwnd)
    }

    /// 防漂移目标元素解析：先按快照路径验证类型与名称，若 DOM 轻微变化则按语义特征在窗口后代中重定位。
    fn resolve_target_element(
        &self,
        walker: &ComPtr,
        win_elem: &ComPtr,
        target: &UiaNodeInfo,
        require_unique_name: bool,
    ) -> Option<ComPtr> {
        if !target.node_id.starts_with("fallback.") {
            if let Some(elem) = resolve_node_by_path(walker, win_elem, &target.node_id) {
                let ct = UiaControlType::from_id(elem_control_type(&elem));
                let name = elem_name(&elem);
                let ct_ok = ct == target.control_type;
                let name_ok = target.name.is_empty() || name.eq_ignore_ascii_case(&target.name);
                if ct_ok && name_ok {
                    return Some(elem);
                }
            }
        }

        let cond = self.create_true_condition().ok()?;
        let all = elem_find_all(win_elem, TREE_SCOPE_DESCENDANTS, &cond).ok()?;
        let len = array_len(&all);

        let mut exact_class_matches: Vec<(ComPtr, UiaRect, bool, bool)> = Vec::new();
        let mut fallback_matches: Vec<(ComPtr, UiaRect, bool, bool)> = Vec::new();

        for i in 0..len {
            let Some(cand) = array_get(&all, i) else {
                continue;
            };
            let ct = UiaControlType::from_id(elem_control_type(&cand));
            if ct != target.control_type {
                continue;
            }
            let name = elem_name(&cand);
            if !target.name.is_empty() && !name.eq_ignore_ascii_case(&target.name) {
                continue;
            }
            let aid = elem_automation_id(&cand);
            if !target.automation_id.is_empty() && !aid.is_empty() && aid != target.automation_id {
                continue;
            }
            let cls = elem_class_name(&cand);
            let en = elem_is_enabled(&cand);
            let off = elem_is_offscreen(&cand);
            let rc = elem_bounding_rect(&cand);

            if !target.class_name.is_empty() && cls == target.class_name {
                exact_class_matches.push((cand, rc, en, off));
            } else {
                fallback_matches.push((cand, rc, en, off));
            }
        }

        let mut chosen = if !exact_class_matches.is_empty() {
            exact_class_matches
        } else {
            fallback_matches
        };

        // 优先保留可用且在屏内的控件
        let visible_enabled: Vec<_> = chosen
            .iter()
            .enumerate()
            .filter(|(_, (_, _, en, off))| *en && !*off)
            .map(|(i, _)| i)
            .collect();

        if require_unique_name {
            if visible_enabled.len() == 1 {
                return Some(chosen.swap_remove(visible_enabled[0]).0);
            }
            if visible_enabled.is_empty() && chosen.len() == 1 {
                return Some(chosen.swap_remove(0).0);
            }
            return None;
        }

        // 输入框等非会话列表项：若同类多个命中，优先选择页面最底部（bounds.top 最大）的可见启用控件
        let is_input_kind = matches!(
            target.control_type,
            UiaControlType::Edit | UiaControlType::ComboBox
        );
        if visible_enabled.len() == 1 {
            return Some(chosen.swap_remove(visible_enabled[0]).0);
        }
        if is_input_kind && !visible_enabled.is_empty() {
            let best_idx = *visible_enabled.iter().max_by_key(|&&i| chosen[i].1.top)?;
            return Some(chosen.swap_remove(best_idx).0);
        }
        if chosen.len() == 1 {
            return Some(chosen.swap_remove(0).0);
        }
        None
    }

    /// 扫描窗口后代中可见且启用的「发送」按钮；多个命中时优先选与 `input_bounds` 垂直距离最近的按钮。
    fn find_enabled_send_button(
        &self,
        win_elem: &ComPtr,
        input_bounds: UiaRect,
    ) -> Option<(ComPtr, String)> {
        let cond = self.create_true_condition().ok()?;
        let all = elem_find_all(win_elem, TREE_SCOPE_DESCENDANTS, &cond).ok()?;
        let len = array_len(&all);

        let mut best: Option<(i32, ComPtr, String)> = None;
        for i in 0..len {
            let Some(cand) = array_get(&all, i) else {
                continue;
            };
            if UiaControlType::from_id(elem_control_type(&cand)) != UiaControlType::Button {
                continue;
            }
            if !elem_is_enabled(&cand) || elem_is_offscreen(&cand) {
                continue;
            }
            let name = elem_name(&cand);
            if !is_com_send_button_name(&name) {
                continue;
            }
            let rc = elem_bounding_rect(&cand);
            let dist = if input_bounds.is_valid() && rc.is_valid() {
                let iy = (input_bounds.top + input_bounds.bottom) / 2;
                let by = (rc.top + rc.bottom) / 2;
                (by - iy).abs()
            } else {
                0
            };
            let replace = match &best {
                None => true,
                Some((best_dist, _, _)) => dist < *best_dist,
            };
            if replace {
                best = Some((dist, cand, name));
            }
        }
        best.map(|(_, elem, name)| (elem, name))
    }

    /// 检查当前窗口是否存在可见且启用的明确停止生成按钮（用于发送按钮点击后的状态确认）。
    fn has_visible_stop_button(&self, win_elem: &ComPtr) -> bool {
        let Ok(cond) = self.create_true_condition() else {
            return false;
        };
        let Ok(all) = elem_find_all(win_elem, TREE_SCOPE_DESCENDANTS, &cond) else {
            return false;
        };
        let len = array_len(&all);
        for i in 0..len {
            let Some(cand) = array_get(&all, i) else {
                continue;
            };
            if UiaControlType::from_id(elem_control_type(&cand)) != UiaControlType::Button {
                continue;
            }
            if !elem_is_enabled(&cand) || elem_is_offscreen(&cand) {
                continue;
            }
            let name = elem_name(&cand);
            let cls = elem_class_name(&cand);
            if is_com_stop_button(&name, &cls) {
                return true;
            }
        }
        false
    }

    /// 优先通过 `IUIAutomationInvokePattern::Invoke` 触发单次点击（不抢占全局键盘）。
    pub fn invoke_node(&self, hwnd: isize, target: &UiaNodeInfo) -> Result<String, String> {
        let win_elem = self.element_from_handle(hwnd)?;
        let walker = self.control_view_walker()?;
        let elem = self
            .resolve_target_element(&walker, &win_elem, target, true)
            .ok_or_else(|| {
                format!(
                    "无法通过 UIA 路径 {} 重新定位按钮 `{}`",
                    target.node_id, target.name
                )
            })?;

        if !elem_is_enabled(&elem) || elem_is_offscreen(&elem) {
            return Err(format!(
                "按钮 `{}` 当前不可用或已离开可视区域，已中止点击",
                target.name
            ));
        }
        let current_name = elem_name(&elem);
        if !target.name.is_empty() && !current_name.eq_ignore_ascii_case(&target.name) {
            return Err(format!(
                "按钮名称已变化（期望 `{}`，实际 `{}`），为防误点已中止",
                target.name, current_name
            ));
        }

        invoke_element_once(&elem, &target.name)
    }

    /// 滚动到可见并通过 `SelectionItemPattern::Select` / `InvokePattern::Invoke` / `LegacyIAccessible::DoDefaultAction` 打开侧边栏会话。
    pub fn select_or_invoke_node(
        &self,
        hwnd: isize,
        target: &UiaNodeInfo,
    ) -> Result<String, String> {
        let win_elem = self.element_from_handle(hwnd)?;
        let walker = self.control_view_walker()?;
        let elem = self
            .resolve_target_element(&walker, &win_elem, target, true)
            .ok_or_else(|| {
                format!(
                    "无法通过 UIA 路径 {} 定位目标会话节点 `{}`",
                    target.node_id, target.name
                )
            })?;

        if !elem_is_enabled(&elem) {
            return Err(format!("目标会话节点 `{}` 当前不可用", target.name));
        }
        // 若支持 ScrollItemPattern，先滚动到可视区域（绝不坐标滚动）
        if let Some(scroll) =
            elem_get_pattern(&elem, UIA_SCROLL_ITEM_PATTERN_ID, &IID_SCROLL_ITEM_PATTERN)
        {
            unsafe {
                let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                    std::mem::transmute(vtable_slot(scroll.raw(), 3));
                let _ = f(scroll.raw());
                std::thread::sleep(std::time::Duration::from_millis(120));
            }
        }

        if let Some(sel) = elem_get_pattern(
            &elem,
            UIA_SELECTION_ITEM_PATTERN_ID,
            &IID_SELECTION_ITEM_PATTERN,
        ) {
            unsafe {
                let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                    std::mem::transmute(vtable_slot(sel.raw(), 3));
                if f(sel.raw()) >= 0 {
                    return Ok("IUIAutomationSelectionItemPattern::Select".to_string());
                }
            }
        }

        invoke_element_once(&elem, &target.name)
    }

    /// 展开折叠的项目分组或导航菜单（`ExpandCollapsePattern::Expand` 或 `InvokePattern`）。
    pub fn expand_node(&self, hwnd: isize, target: &UiaNodeInfo) -> Result<String, String> {
        let win_elem = self.element_from_handle(hwnd)?;
        let walker = self.control_view_walker()?;
        let elem = self
            .resolve_target_element(&walker, &win_elem, target, true)
            .ok_or_else(|| {
                format!(
                    "无法通过 UIA 路径 {} 定位折叠节点 `{}`",
                    target.node_id, target.name
                )
            })?;

        if let Some(ec) = elem_get_pattern(
            &elem,
            UIA_EXPAND_COLLAPSE_PATTERN_ID,
            &IID_EXPAND_COLLAPSE_PATTERN,
        ) {
            unsafe {
                let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                    std::mem::transmute(vtable_slot(ec.raw(), 3));
                if f(ec.raw()) >= 0 {
                    return Ok("IUIAutomationExpandCollapsePattern::Expand".to_string());
                }
            }
        }
        invoke_element_once(&elem, &target.name)
    }

    /// 向侧边栏会话搜索框写入搜索词（仅使用 UIA ValuePattern / LegacyIAccessible::SetValue）。
    pub fn enter_search_query(
        &self,
        hwnd: isize,
        search_node: &UiaNodeInfo,
        query: &str,
    ) -> Result<String, String> {
        let win_elem = self.element_from_handle(hwnd)?;
        let walker = self.control_view_walker()?;
        let elem = self
            .resolve_target_element(&walker, &win_elem, search_node, false)
            .ok_or_else(|| format!("无法通过 UIA 路径 {} 定位搜索框", search_node.node_id))?;

        if !elem_is_enabled(&elem) || elem_is_offscreen(&elem) {
            return Err("会话搜索框当前不可用".to_string());
        }
        let _ = elem_set_focus(&elem);
        if let Some(vp) = elem_get_pattern(&elem, UIA_VALUE_PATTERN_ID, &IID_VALUE_PATTERN) {
            if !value_pattern_is_read_only(&vp) {
                let bstr = BstrGuard::from_str(query);
                unsafe {
                    let f: unsafe extern "system" fn(*mut c_void, *mut u16) -> HRESULT =
                        std::mem::transmute(vtable_slot(vp.raw(), 3));
                    if f(vp.raw(), bstr.as_ptr()) >= 0 {
                        return Ok("IUIAutomationValuePattern::SetValue(SearchBox)".to_string());
                    }
                }
            }
        }
        if let Some(leg) = elem_get_pattern(
            &elem,
            UIA_LEGACY_IACCESSIBLE_PATTERN_ID,
            &IID_LEGACY_PATTERN,
        ) {
            let bstr = BstrGuard::from_str(query);
            unsafe {
                let f: unsafe extern "system" fn(*mut c_void, *mut u16) -> HRESULT =
                    std::mem::transmute(vtable_slot(leg.raw(), 5));
                if f(leg.raw(), bstr.as_ptr()) >= 0 {
                    return Ok("LegacyIAccessible::SetValue(SearchBox)".to_string());
                }
            }
        }
        Err("会话搜索框不支持 ValuePattern 写入".to_string())
    }

    /// 定位已验证的空输入框，按编辑器类型执行分层写入 + 强制回读校验，
    /// 再优先调用已启用的「发送」按钮 `InvokePattern` 提交（无按钮或未提交时回退单次 Enter），严禁空发或双发。
    pub fn submit_input_node(
        &self,
        hwnd: isize,
        target: &UiaNodeInfo,
        text: &str,
    ) -> Result<String, String> {
        let win_elem = self.element_from_handle(hwnd)?;
        let walker = self.control_view_walker()?;
        let elem = self
            .resolve_target_element(&walker, &win_elem, target, false)
            .ok_or_else(|| format!("无法通过 UIA 路径 {} 重新定位输入框", target.node_id))?;

        if !elem_is_enabled(&elem) || elem_is_offscreen(&elem) {
            return Err("输入框当前不可用或不可见，已放弃自动输入".to_string());
        }

        let existing = read_element_text_value(&elem);
        if let Some(val) = existing {
            if !is_blank_editor_text(&val) {
                return Err("输入框包含未发送内容，为避免覆盖用户输入已中止".to_string());
            }
        } else {
            return Err("无法可靠确认输入框为空，为安全起见放弃自动输入".to_string());
        }

        let input_bounds = elem_bounding_rect(&elem);
        self.ensure_window_accessible(hwnd)?;
        elem_set_focus(&elem)?;
        std::thread::sleep(std::time::Duration::from_millis(120));

        if !crate::uia::session::is_foreground_window(hwnd) {
            return Err(
                "聚焦输入框后检测到目标窗口未处于前台（可能存在用户操作冲突），已立即停止输入"
                    .to_string(),
            );
        }

        let is_rich = is_rich_contenteditable_input(target, &elem);
        let verify_written = |el: &ComPtr| -> bool {
            editor_contains_text(el, text)
                || self
                    .find_enabled_send_button(&win_elem, input_bounds)
                    .is_some()
        };
        let is_still_empty = |el: &ComPtr| -> bool {
            read_element_text_value(el).is_some_and(|v| is_blank_editor_text(&v))
        };

        let mut write_method: Option<&'static str> = None;

        if is_rich {
            // 富文本编辑器（ProseMirror / Lexical / ComboBox）：优先走真实输入事件，绝不盲信 SetValue 的 S_OK
            if crate::uia::session::guarded_clipboard_paste(hwnd, text).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(180));
                if verify_written(&elem) {
                    write_method = Some("GuardedClipboardPaste");
                }
            }
            if write_method.is_none() && is_still_empty(&elem) {
                let _ = elem_set_focus(&elem);
                if crate::uia::session::send_unicode_text(hwnd, text).is_ok() {
                    std::thread::sleep(std::time::Duration::from_millis(180));
                    if verify_written(&elem) {
                        write_method = Some("UnicodeSendInput");
                    }
                }
            }
            if write_method.is_none() && is_still_empty(&elem) && try_set_value_pattern(&elem, text)
            {
                std::thread::sleep(std::time::Duration::from_millis(150));
                if verify_written(&elem) {
                    write_method = Some("ValuePattern::SetValue");
                }
            }
        } else {
            // 普通原生 Edit：优先 ValuePattern / LegacyIAccessible，未生效时回退剪贴板与 Unicode 键入
            if try_set_value_pattern(&elem, text) {
                std::thread::sleep(std::time::Duration::from_millis(120));
                if verify_written(&elem) {
                    write_method = Some("ValuePattern::SetValue");
                }
            }
            if write_method.is_none() && is_still_empty(&elem) && try_set_legacy_value(&elem, text)
            {
                std::thread::sleep(std::time::Duration::from_millis(120));
                if verify_written(&elem) {
                    write_method = Some("LegacyIAccessible::SetValue");
                }
            }
            if write_method.is_none() && is_still_empty(&elem) {
                let _ = elem_set_focus(&elem);
                if crate::uia::session::guarded_clipboard_paste(hwnd, text).is_ok() {
                    std::thread::sleep(std::time::Duration::from_millis(180));
                    if verify_written(&elem) {
                        write_method = Some("GuardedClipboardPaste");
                    }
                }
            }
            if write_method.is_none() && is_still_empty(&elem) {
                let _ = elem_set_focus(&elem);
                if crate::uia::session::send_unicode_text(hwnd, text).is_ok() {
                    std::thread::sleep(std::time::Duration::from_millis(180));
                    if verify_written(&elem) {
                        write_method = Some("UnicodeSendInput");
                    }
                }
            }
        }

        let Some(written_by) = write_method else {
            return Err(format!(
                "已尝试多种写入方式向输入框写入 `{text}`，但回读未确认文本进入编辑器且未检测到启用发送按钮（严禁空发 Enter）"
            ));
        };

        // 等待前端框架刷新「发送」按钮禁用状态
        std::thread::sleep(std::time::Duration::from_millis(150));

        if let Some((send_btn, btn_name)) = self.find_enabled_send_button(&win_elem, input_bounds) {
            if invoke_element_once(&send_btn, &btn_name).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(350));
                let cleared =
                    read_element_text_value(&elem).is_some_and(|v| is_blank_editor_text(&v));
                let still_has_text = editor_contains_text(&elem, text);
                if cleared || self.has_visible_stop_button(&win_elem) || !still_has_text {
                    return Ok(format!("{written_by} + InvokeSendButton({btn_name})"));
                }
                // 仅当点击发送按钮后输入框依然完整保留文本且未出现停止按钮时，复核焦点后补发单次 Enter
                if !crate::uia::session::is_foreground_window(hwnd) {
                    return Err(
                        "点击发送按钮后目标未清屏且窗口已失焦，已中止补发 Enter".to_string()
                    );
                }
                let _ = elem_set_focus(&elem);
                std::thread::sleep(std::time::Duration::from_millis(80));
                crate::uia::session::send_single_enter(hwnd)?;
                std::thread::sleep(std::time::Duration::from_millis(300));
                return Ok(format!("{written_by} + SendBtnFallbackEnter"));
            }
        }

        if !crate::uia::session::is_foreground_window(hwnd) {
            return Err("发送 Enter 前检测到前台窗口焦点已变化，已中止发送".to_string());
        }
        let _ = elem_set_focus(&elem);
        std::thread::sleep(std::time::Duration::from_millis(80));
        crate::uia::session::send_single_enter(hwnd)?;
        std::thread::sleep(std::time::Duration::from_millis(300));
        Ok(format!("{written_by} + Enter"))
    }
}

impl Drop for ComUiaSession {
    fn drop(&mut self) {
        let dummy = std::ptr::null_mut();
        let old = std::mem::replace(&mut self.automation.0, dummy);
        unsafe { com_release(old) };
        if self.initialized_com {
            unsafe { CoUninitialize() };
        }
    }
}

fn elem_find_all(elem: &ComPtr, scope: i32, cond: &ComPtr) -> Result<ComPtr, String> {
    unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            i32,
            *mut c_void,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(vtable_slot(elem.raw(), 6));
        let mut out: *mut c_void = std::ptr::null_mut();
        let hr = f(elem.raw(), scope, cond.raw(), &mut out);
        if hr < 0 || out.is_null() {
            return Err(format!("FindAll 失败 (HRESULT=0x{:08X})", hr as u32));
        }
        Ok(ComPtr(out))
    }
}

fn array_len(arr: &ComPtr) -> i32 {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(vtable_slot(arr.raw(), 3));
        let mut len: i32 = 0;
        if f(arr.raw(), &mut len) >= 0 {
            len.max(0)
        } else {
            0
        }
    }
}

fn array_get(arr: &ComPtr, index: i32) -> Option<ComPtr> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(vtable_slot(arr.raw(), 4));
        let mut out: *mut c_void = std::ptr::null_mut();
        if f(arr.raw(), index, &mut out) >= 0 {
            ComPtr::new(out)
        } else {
            None
        }
    }
}

fn walker_first_child(walker: &ComPtr, elem: &ComPtr) -> Option<ComPtr> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(vtable_slot(walker.raw(), 4));
        let mut out: *mut c_void = std::ptr::null_mut();
        if f(walker.raw(), elem.raw(), &mut out) >= 0 {
            ComPtr::new(out)
        } else {
            None
        }
    }
}

fn walker_next_sibling(walker: &ComPtr, elem: &ComPtr) -> Option<ComPtr> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(vtable_slot(walker.raw(), 6));
        let mut out: *mut c_void = std::ptr::null_mut();
        if f(walker.raw(), elem.raw(), &mut out) >= 0 {
            ComPtr::new(out)
        } else {
            None
        }
    }
}

fn elem_set_focus(elem: &ComPtr) -> Result<(), String> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            std::mem::transmute(vtable_slot(elem.raw(), 3));
        let hr = f(elem.raw());
        if hr >= 0 {
            Ok(())
        } else {
            Err(format!("UIA SetFocus 失败 (HRESULT=0x{:08X})", hr as u32))
        }
    }
}

fn elem_get_pattern(elem: &ComPtr, pattern_id: i32, iid: &GUID) -> Option<ComPtr> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(vtable_slot(elem.raw(), 16));
        let mut unk: *mut c_void = std::ptr::null_mut();
        if f(elem.raw(), pattern_id, &mut unk) < 0 || unk.is_null() {
            return None;
        }
        let unk_guard = ComPtr(unk);
        com_query_interface(unk_guard.raw(), iid).and_then(ComPtr::new)
    }
}

fn elem_process_id(elem: &ComPtr) -> i32 {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(vtable_slot(elem.raw(), 20));
        let mut v: i32 = 0;
        if f(elem.raw(), &mut v) >= 0 {
            v
        } else {
            0
        }
    }
}

fn elem_control_type(elem: &ComPtr) -> i32 {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(vtable_slot(elem.raw(), 21));
        let mut v: i32 = 0;
        if f(elem.raw(), &mut v) >= 0 {
            v
        } else {
            0
        }
    }
}

fn elem_bstr_prop(elem: &ComPtr, slot: usize) -> String {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> HRESULT =
            std::mem::transmute(vtable_slot(elem.raw(), slot));
        let mut bstr: *mut u16 = std::ptr::null_mut();
        if f(elem.raw(), &mut bstr) >= 0 {
            bstr_to_string_and_free(bstr)
        } else {
            String::new()
        }
    }
}

fn elem_bool_prop(elem: &ComPtr, slot: usize) -> bool {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(vtable_slot(elem.raw(), slot));
        let mut v: i32 = 0;
        f(elem.raw(), &mut v) >= 0 && v != 0
    }
}

fn elem_name(elem: &ComPtr) -> String {
    elem_bstr_prop(elem, 23)
}
fn elem_is_enabled(elem: &ComPtr) -> bool {
    elem_bool_prop(elem, 28)
}
fn elem_automation_id(elem: &ComPtr) -> String {
    elem_bstr_prop(elem, 29)
}
fn elem_class_name(elem: &ComPtr) -> String {
    elem_bstr_prop(elem, 30)
}
fn elem_is_offscreen(elem: &ComPtr) -> bool {
    elem_bool_prop(elem, 38)
}
fn elem_aria_role(elem: &ComPtr) -> String {
    elem_bstr_prop(elem, 45)
}

fn elem_native_hwnd(elem: &ComPtr) -> isize {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(vtable_slot(elem.raw(), 36));
        let mut h: *mut c_void = std::ptr::null_mut();
        if f(elem.raw(), &mut h) >= 0 {
            h as isize
        } else {
            0
        }
    }
}

fn elem_bounding_rect(elem: &ComPtr) -> UiaRect {
    unsafe {
        // CurrentBoundingRectangle = slot 43
        let f: unsafe extern "system" fn(*mut c_void, *mut RECT) -> HRESULT =
            std::mem::transmute(vtable_slot(elem.raw(), 43));
        let mut rc: RECT = std::mem::zeroed();
        if f(elem.raw(), &mut rc) >= 0 {
            UiaRect {
                left: rc.left,
                top: rc.top,
                right: rc.right,
                bottom: rc.bottom,
            }
        } else {
            UiaRect::default()
        }
    }
}

fn value_pattern_current_value(pat: &ComPtr) -> Option<String> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> HRESULT =
            std::mem::transmute(vtable_slot(pat.raw(), 4));
        let mut bstr: *mut u16 = std::ptr::null_mut();
        if f(pat.raw(), &mut bstr) >= 0 {
            Some(bstr_to_string_and_free(bstr))
        } else {
            None
        }
    }
}

fn value_pattern_is_read_only(pat: &ComPtr) -> bool {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(vtable_slot(pat.raw(), 5));
        let mut ro: i32 = 1;
        f(pat.raw(), &mut ro) >= 0 && ro != 0
    }
}

fn text_pattern_document_text(pat: &ComPtr, max_chars: i32) -> Option<String> {
    unsafe {
        let get_range: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(vtable_slot(pat.raw(), 7));
        let mut range_ptr: *mut c_void = std::ptr::null_mut();
        if get_range(pat.raw(), &mut range_ptr) < 0 || range_ptr.is_null() {
            return None;
        }
        let range = ComPtr(range_ptr);
        let get_text: unsafe extern "system" fn(*mut c_void, i32, *mut *mut u16) -> HRESULT =
            std::mem::transmute(vtable_slot(range.raw(), 12));
        let mut bstr: *mut u16 = std::ptr::null_mut();
        if get_text(range.raw(), max_chars, &mut bstr) >= 0 {
            Some(bstr_to_string_and_free(bstr))
        } else {
            None
        }
    }
}

fn legacy_pattern_current_value(pat: &ComPtr) -> Option<String> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> HRESULT =
            std::mem::transmute(vtable_slot(pat.raw(), 8));
        let mut bstr: *mut u16 = std::ptr::null_mut();
        if f(pat.raw(), &mut bstr) >= 0 {
            Some(bstr_to_string_and_free(bstr))
        } else {
            None
        }
    }
}

fn selection_item_is_selected(pat: &ComPtr) -> bool {
    unsafe {
        // CurrentIsSelected = slot 6
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(vtable_slot(pat.raw(), 6));
        let mut v: i32 = 0;
        f(pat.raw(), &mut v) >= 0 && v != 0
    }
}

fn expand_collapse_is_expanded(pat: &ComPtr) -> Option<bool> {
    unsafe {
        // CurrentExpandCollapseState = slot 5 (0=Collapsed, 1=Expanded, 2=PartiallyExpanded, 3=LeafNode)
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(vtable_slot(pat.raw(), 5));
        let mut state: i32 = 3;
        if f(pat.raw(), &mut state) >= 0 {
            match state {
                0 => Some(false),
                1 | 2 => Some(true),
                _ => None,
            }
        } else {
            None
        }
    }
}

fn read_element_text_value(elem: &ComPtr) -> Option<String> {
    if let Some(vp) = elem_get_pattern(elem, UIA_VALUE_PATTERN_ID, &IID_VALUE_PATTERN) {
        if let Some(v) = value_pattern_current_value(&vp) {
            return Some(v);
        }
    }
    if let Some(tp) = elem_get_pattern(elem, UIA_TEXT_PATTERN_ID, &IID_TEXT_PATTERN) {
        if let Some(v) = text_pattern_document_text(&tp, 512) {
            return Some(v);
        }
    }
    if let Some(lp) = elem_get_pattern(elem, UIA_LEGACY_IACCESSIBLE_PATTERN_ID, &IID_LEGACY_PATTERN)
    {
        if let Some(v) = legacy_pattern_current_value(&lp) {
            return Some(v);
        }
    }
    None
}

fn is_ignored_helper_window_class(cls: &str) -> bool {
    let l = cls.trim().to_ascii_lowercase();
    if l.is_empty() {
        return false;
    }
    l.starts_with("sopy_")
        || l == "ime"
        || l.contains("msctfime")
        || l == "default ime"
        || l == "cicerouiwndframe"
        || l == "tooltips_class32"
        || l == "chrome_systemmessagewindow"
        || l == "gdi+ hook window class"
}

fn is_blank_editor_text(s: &str) -> bool {
    s.chars().all(|c| {
        c.is_whitespace() || matches!(c, '\r' | '\n' | '\u{200B}' | '\u{FEFF}' | '\u{00A0}')
    })
}

fn editor_contains_text(elem: &ComPtr, expected: &str) -> bool {
    let target = expected.trim();
    if target.is_empty() {
        return false;
    }
    read_element_text_value(elem).is_some_and(|val| {
        let cleaned: String = val
            .chars()
            .filter(|c| !matches!(c, '\r' | '\u{200B}' | '\u{FEFF}' | '\u{00A0}'))
            .collect();
        cleaned.contains(target)
    })
}

fn is_rich_contenteditable_input(target: &UiaNodeInfo, elem: &ComPtr) -> bool {
    let cls_l = elem_class_name(elem).to_ascii_lowercase();
    let target_cls_l = target.class_name.to_ascii_lowercase();
    let rich_marker = |s: &str| {
        s.contains("prosemirror")
            || s.contains("lexical")
            || s.contains("tiptap")
            || s.contains("slate")
            || s.contains("ql-editor")
            || s.contains("contenteditable")
    };
    if rich_marker(&cls_l) || rich_marker(&target_cls_l) {
        return true;
    }
    if target.control_type == UiaControlType::ComboBox
        || UiaControlType::from_id(elem_control_type(elem)) == UiaControlType::ComboBox
    {
        return true;
    }
    elem_get_pattern(elem, UIA_TEXT_PATTERN_ID, &IID_TEXT_PATTERN).is_some()
}

fn try_set_value_pattern(elem: &ComPtr, text: &str) -> bool {
    let Some(val_pat) = elem_get_pattern(elem, UIA_VALUE_PATTERN_ID, &IID_VALUE_PATTERN) else {
        return false;
    };
    if value_pattern_is_read_only(&val_pat) {
        return false;
    }
    let bstr = BstrGuard::from_str(text);
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut u16) -> HRESULT =
            std::mem::transmute(vtable_slot(val_pat.raw(), 3));
        f(val_pat.raw(), bstr.as_ptr()) >= 0
    }
}

fn try_set_legacy_value(elem: &ComPtr, text: &str) -> bool {
    let Some(leg) = elem_get_pattern(elem, UIA_LEGACY_IACCESSIBLE_PATTERN_ID, &IID_LEGACY_PATTERN)
    else {
        return false;
    };
    let bstr = BstrGuard::from_str(text);
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut u16) -> HRESULT =
            std::mem::transmute(vtable_slot(leg.raw(), 5));
        f(leg.raw(), bstr.as_ptr()) >= 0
    }
}

fn invoke_element_once(elem: &ComPtr, label: &str) -> Result<String, String> {
    if let Some(inv) = elem_get_pattern(elem, UIA_INVOKE_PATTERN_ID, &IID_INVOKE_PATTERN) {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                std::mem::transmute(vtable_slot(inv.raw(), 3));
            if f(inv.raw()) >= 0 {
                return Ok("IUIAutomationInvokePattern::Invoke".to_string());
            }
        }
    }
    if let Some(leg) =
        elem_get_pattern(elem, UIA_LEGACY_IACCESSIBLE_PATTERN_ID, &IID_LEGACY_PATTERN)
    {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                std::mem::transmute(vtable_slot(leg.raw(), 4));
            if f(leg.raw()) >= 0 {
                return Ok("IUIAutomationLegacyIAccessiblePattern::DoDefaultAction".to_string());
            }
        }
    }
    Err(format!(
        "控件 `{label}` 不支持 InvokePattern 或 LegacyIAccessible::DoDefaultAction（严禁坐标盲点）"
    ))
}

fn is_com_send_button_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() || lower.len() > 32 {
        return false;
    }
    if lower.contains("feedback") || lower.contains("反馈") || lower.contains("email") {
        return false;
    }
    matches!(
        lower.as_str(),
        "send" | "send message" | "submit" | "发送" | "提交"
    )
}

fn is_com_stop_button(name: &str, class_name: &str) -> bool {
    let cls_l = class_name.to_ascii_lowercase();
    if cls_l.contains("agy-stop-button") {
        return true;
    }
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() || lower.len() > 40 {
        return false;
    }
    matches!(
        lower.as_str(),
        "stop"
            | "stop generating"
            | "stop response"
            | "cancel generation"
            | "cancel (ctrl+d)"
            | "停止"
            | "停止生成"
            | "停止响应"
            | "中止生成"
    )
}

fn is_com_continue_button_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() || lower.len() > 40 {
        return false;
    }
    matches!(
        lower.as_str(),
        "continue"
            | "continue generating"
            | "retry"
            | "try again"
            | "resume"
            | "继续"
            | "继续生成"
            | "重试"
            | "重新尝试"
            | "再次尝试"
    )
}

/// 当主 DFS 树达到节点上限/超时时，补充采集关键节点（RootWebArea、底部 Edit/ComboBox 及发送/停止/继续按钮）。
fn supplement_truncated_nodes(win_elem: &ComPtr, true_cond: &ComPtr, out: &mut Vec<UiaNodeInfo>) {
    let Ok(all) = elem_find_all(win_elem, TREE_SCOPE_DESCENDANTS, true_cond) else {
        return;
    };
    let len = array_len(&all);
    let mut added = 0usize;
    for i in 0..len {
        if added >= 64 {
            break;
        }
        let Some(elem) = array_get(&all, i) else {
            continue;
        };
        let ct = UiaControlType::from_id(elem_control_type(&elem));
        let aid = elem_automation_id(&elem);
        let name = elem_name(&elem);
        let cls = elem_class_name(&elem);

        let keep = (ct == UiaControlType::Document && aid == "RootWebArea")
            || matches!(ct, UiaControlType::Edit | UiaControlType::ComboBox)
            || (ct == UiaControlType::Button
                && (is_com_send_button_name(&name)
                    || is_com_stop_button(&name, &cls)
                    || is_com_continue_button_name(&name)
                    || name.starts_with("Conversation:")));
        if !keep {
            continue;
        }

        let bounds = elem_bounding_rect(&elem);
        let already = out.iter().any(|n| {
            n.control_type == ct && n.name == name && n.automation_id == aid && n.bounds == bounds
        });
        if already {
            continue;
        }

        let node_id = format!("fallback.{added}");
        let mut info = build_node_info(&elem, node_id, 9, ct, name, aid, cls, bounds);
        if info.control_type == UiaControlType::Button && info.aria_role.is_empty() {
            info.aria_role = "button".to_string();
        }
        out.push(info);
        added += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn build_node_info(
    elem: &ComPtr,
    node_id: String,
    depth: usize,
    ct: UiaControlType,
    name: String,
    automation_id: String,
    class_name: String,
    bounds: UiaRect,
) -> UiaNodeInfo {
    let aria_role = elem_aria_role(elem);
    let is_enabled = elem_is_enabled(elem);
    let is_offscreen = elem_is_offscreen(elem);

    let is_custom_textbox =
        ct == UiaControlType::Custom && aria_role.eq_ignore_ascii_case("textbox");
    let probe_interactive = matches!(
        ct,
        UiaControlType::Button
            | UiaControlType::ComboBox
            | UiaControlType::Edit
            | UiaControlType::Document
            | UiaControlType::ListItem
            | UiaControlType::TreeItem
            | UiaControlType::TabItem
            | UiaControlType::Hyperlink
    ) || is_custom_textbox;
    let (
        has_invoke,
        has_value,
        value_read_only,
        has_text,
        has_legacy,
        has_selection_item,
        is_selected,
        has_expand_collapse,
        is_expanded,
        has_scroll_item,
        value,
    ) = if probe_interactive {
        let inv = if matches!(
            ct,
            UiaControlType::Button
                | UiaControlType::Hyperlink
                | UiaControlType::ListItem
                | UiaControlType::TreeItem
        ) {
            elem_get_pattern(elem, UIA_INVOKE_PATTERN_ID, &IID_INVOKE_PATTERN).is_some()
        } else {
            false
        };
        let vp =
            if matches!(ct, UiaControlType::Edit | UiaControlType::ComboBox) || is_custom_textbox {
                elem_get_pattern(elem, UIA_VALUE_PATTERN_ID, &IID_VALUE_PATTERN)
            } else {
                None
            };
        let tp =
            if matches!(ct, UiaControlType::Edit | UiaControlType::ComboBox) || is_custom_textbox {
                elem_get_pattern(elem, UIA_TEXT_PATTERN_ID, &IID_TEXT_PATTERN)
            } else {
                None
            };
        let lp = if matches!(
            ct,
            UiaControlType::Button
                | UiaControlType::ComboBox
                | UiaControlType::Edit
                | UiaControlType::ListItem
                | UiaControlType::TreeItem
                | UiaControlType::Hyperlink
        ) {
            elem_get_pattern(elem, UIA_LEGACY_IACCESSIBLE_PATTERN_ID, &IID_LEGACY_PATTERN)
        } else {
            None
        };
        let sel = if matches!(
            ct,
            UiaControlType::ListItem | UiaControlType::TreeItem | UiaControlType::TabItem
        ) {
            elem_get_pattern(
                elem,
                UIA_SELECTION_ITEM_PATTERN_ID,
                &IID_SELECTION_ITEM_PATTERN,
            )
        } else {
            None
        };
        let ec = if matches!(
            ct,
            UiaControlType::Button | UiaControlType::TreeItem | UiaControlType::ListItem
        ) {
            elem_get_pattern(
                elem,
                UIA_EXPAND_COLLAPSE_PATTERN_ID,
                &IID_EXPAND_COLLAPSE_PATTERN,
            )
        } else {
            None
        };
        let scroll = if matches!(ct, UiaControlType::ListItem | UiaControlType::TreeItem) {
            elem_get_pattern(elem, UIA_SCROLL_ITEM_PATTERN_ID, &IID_SCROLL_ITEM_PATTERN).is_some()
        } else {
            false
        };

        let ro = vp.as_ref().is_none_or(value_pattern_is_read_only);
        let val = vp
            .as_ref()
            .and_then(value_pattern_current_value)
            .or_else(|| tp.as_ref().and_then(|t| text_pattern_document_text(t, 256)))
            .or_else(|| {
                if matches!(ct, UiaControlType::Edit | UiaControlType::ComboBox) {
                    lp.as_ref().and_then(legacy_pattern_current_value)
                } else {
                    None
                }
            });

        (
            inv,
            vp.is_some(),
            ro,
            tp.is_some(),
            lp.is_some(),
            sel.is_some(),
            sel.as_ref().is_some_and(selection_item_is_selected),
            ec.is_some(),
            ec.as_ref().and_then(expand_collapse_is_expanded),
            scroll,
            val,
        )
    } else {
        (
            false, false, true, false, false, false, false, false, None, false, None,
        )
    };

    UiaNodeInfo {
        node_id,
        depth,
        control_type: ct,
        name,
        automation_id,
        class_name,
        aria_role,
        value,
        is_enabled,
        is_offscreen,
        has_invoke,
        has_value,
        value_read_only,
        has_text,
        has_legacy,
        has_selection_item,
        is_selected,
        has_expand_collapse,
        is_expanded,
        has_scroll_item,
        bounds,
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_subtree(
    walker: &ComPtr,
    elem: &ComPtr,
    path: &str,
    depth: usize,
    max_depth: usize,
    max_nodes: usize,
    deadline: Instant,
    out: &mut Vec<UiaNodeInfo>,
) {
    if depth > max_depth || out.len() >= max_nodes || Instant::now() >= deadline {
        return;
    }

    let ct = UiaControlType::from_id(elem_control_type(elem));
    let name = elem_name(elem);
    let automation_id = elem_automation_id(elem);
    let class_name = elem_class_name(elem);
    let bounds = elem_bounding_rect(elem);

    out.push(build_node_info(
        elem,
        path.to_string(),
        depth,
        ct,
        name,
        automation_id,
        class_name,
        bounds,
    ));

    if depth == max_depth || out.len() >= max_nodes || Instant::now() >= deadline {
        return;
    }

    let mut child_opt = walker_first_child(walker, elem);
    let mut child_idx = 0usize;
    while let Some(child) = child_opt {
        if out.len() >= max_nodes || Instant::now() >= deadline {
            break;
        }
        let child_path = format!("{path}.{child_idx}");
        walk_subtree(
            walker,
            &child,
            &child_path,
            depth + 1,
            max_depth,
            max_nodes,
            deadline,
            out,
        );
        child_opt = walker_next_sibling(walker, &child);
        child_idx += 1;
    }
}

fn resolve_node_by_path(walker: &ComPtr, root: &ComPtr, path: &str) -> Option<ComPtr> {
    let mut parts = path.split('.');
    let first = parts.next()?;
    if first != "0" {
        return None;
    }
    let mut current_opt: Option<ComPtr> = None;
    for seg in parts {
        let target_idx: usize = seg.parse().ok()?;
        let parent = current_opt.as_ref().unwrap_or(root);
        let mut child_opt = walker_first_child(walker, parent);
        let mut idx = 0usize;
        let mut found = None;
        while let Some(child) = child_opt {
            if idx == target_idx {
                found = Some(child);
                break;
            }
            child_opt = walker_next_sibling(walker, &child);
            idx += 1;
        }
        current_opt = Some(found?);
    }
    current_opt
}

/// 通过 Win32 `QueryFullProcessImageNameW` 获取进程真实可执行文件完整路径。
pub fn query_process_image_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok != 0 && len > 0 {
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            None
        }
    }
}

/// 通过 `kernel32.dll!GetPackageFamilyName` 查询进程 MSIX/AppX 包族身份（精确区分 OpenAI.Codex 与普通 ChatGPT Desktop）。
pub fn query_package_family_name(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let k32: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
        let m = GetModuleHandleW(k32.as_ptr());
        let res = if !m.is_null() {
            if let Some(f) = GetProcAddress(m, c"GetPackageFamilyName".as_ptr().cast()) {
                let func: unsafe extern "system" fn(
                    windows_sys::Win32::Foundation::HANDLE,
                    *mut u32,
                    *mut u16,
                ) -> i32 = std::mem::transmute(f);
                let mut buf = [0u16; 256];
                let mut len = buf.len() as u32;
                let rc = func(h, &mut len, buf.as_mut_ptr());
                if rc == 0 && len > 1 {
                    Some(String::from_utf16_lossy(&buf[..(len as usize - 1)]))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        CloseHandle(h);
        res
    }
}
