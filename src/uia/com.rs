//! 纯 Rust 原生 Windows COM UI Automation 绑定（零外部自动化框架，零重型 crate）。
//!
//! 所有接口 GUID 与 vtable 槽位均已对照本机 Windows 11 `UIAutomationCore.dll` 类型库精确校验：
//! - CUIAutomation: {ff48dba4-60ef-4201-aa87-54103eef594e}
//! - IUIAutomation: {30cbe57d-d9d0-452a-ab13-7ac5ac4825ee}
//! - IUIAutomationElement: {d22108aa-8ac5-49a5-837b-37bbb3d7591e}
//! - IUIAutomationElementArray: {14314595-b4bc-4055-95f2-58f2e42c9855}
//! - IUIAutomationTreeWalker: {4042c624-389c-4afc-a630-9df854a541fc}
//! - IUIAutomationCondition: {352ffba8-0973-437c-a61f-f64cafd81df9}
//! - IUIAutomationInvokePattern: {fb377fbe-8ea6-46d5-9c73-6499642d3059}
//! - IUIAutomationValuePattern: {a94cd8b1-0844-4cd6-9d2d-640537ab39e9}
//! - IUIAutomationTextPattern: {32eba289-3583-42c9-9c59-3b6d9a1e9b6a}
//! - IUIAutomationTextRange: {a543cc6a-f4ae-494b-8239-c814481187a8}
//! - IUIAutomationWindowPattern: {0faef453-9208-43ef-bbb2-3b485177864f}
//! - IUIAutomationLegacyIAccessiblePattern: {828055ad-355b-4435-86d5-3b51c14a9b1b}

#![cfg(windows)]

use crate::uia::types::{UiaControlType, UiaNodeInfo, UiaWindowSnapshot};
use std::ffi::c_void;
use windows_sys::core::{GUID, HRESULT};
use windows_sys::Win32::Foundation::{CloseHandle, HWND, S_FALSE, S_OK};
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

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
const IID_TEXT_PATTERN: GUID = GUID::from_u128(0x32eba289_3583_42c9_9c59_3b6d9a1e9b6a);
const IID_WINDOW_PATTERN: GUID = GUID::from_u128(0x0faef453_9208_43ef_bbb2_3b485177864f);
const IID_LEGACY_PATTERN: GUID = GUID::from_u128(0x828055ad_355b_4435_86d5_3b51c14a9b1b);

// 标准 Windows UIA Pattern IDs
const UIA_INVOKE_PATTERN_ID: i32 = 10000;
const UIA_VALUE_PATTERN_ID: i32 = 10002;
const UIA_WINDOW_PATTERN_ID: i32 = 10009;
const UIA_TEXT_PATTERN_ID: i32 = 10014;
const UIA_LEGACY_IACCESSIBLE_PATTERN_ID: i32 = 10018;

// TreeScope::Children = 2
const TREE_SCOPE_CHILDREN: i32 = 2;

/// 安全读取 COM 对象 vtable 中指定槽位的函数指针。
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

/// RAII COM 指针包装器（自动调用 `IUnknown::Release`）。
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
            // RPC_E_CHANGED_MODE (0x80010106) 表示当前线程已以 STA 初始化，仍可直接调用 UIA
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

    /// 获取桌面根元素 (`IUIAutomation::GetRootElement`, slot 5)。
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

    /// 通过 HWND 获取 UIA 元素 (`IUIAutomation::ElementFromHandle`, slot 6)。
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

    /// 获取 `ControlViewWalker` (slot 14)。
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

    /// 创建 `TrueCondition` (slot 21)。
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

    /// 枚举所有匹配进程过滤条件的顶层窗口并采集其 UIA 控件树快照。
    pub fn enumerate_windows<F>(
        &self,
        mut filter: F,
        max_depth: usize,
        max_nodes: usize,
    ) -> Result<Vec<UiaWindowSnapshot>, String>
    where
        F: FnMut(&str, &str, &str) -> bool,
    {
        let root = self.root_element()?;
        let cond = self.create_true_condition()?;
        let walker = self.control_view_walker()?;
        let children = elem_find_all(&root, TREE_SCOPE_CHILDREN, &cond)?;
        let len = array_len(&children);

        let mut results = Vec::new();
        for idx in 0..len {
            let Some(win_elem) = array_get(&children, idx) else {
                continue;
            };
            let pid = elem_process_id(&win_elem) as u32;
            if pid == 0 {
                continue;
            }
            let exe_path = query_process_image_path(pid).unwrap_or_default();
            let proc_name = std::path::Path::new(&exe_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let title = elem_name(&win_elem);
            if !filter(&exe_path, &proc_name, &title) {
                continue;
            }
            let hwnd = elem_native_hwnd(&win_elem);
            let cls = elem_class_name(&win_elem);
            let is_minimized = hwnd != 0 && unsafe { IsIconic(hwnd as HWND) != 0 };

            let mut nodes = Vec::new();
            walk_subtree(&walker, &win_elem, "0", 0, max_depth, max_nodes, &mut nodes);

            // 若 Electron/Chromium 暴露了控件树，除了顶层 Window 和 1-2 个系统标题栏按钮外，应能看到 Document / Pane / Button / Edit / Text 等子树节点
            let non_chrome_nodes = nodes
                .iter()
                .filter(|n| {
                    n.depth >= 2
                        && matches!(
                            n.control_type,
                            UiaControlType::Document
                                | UiaControlType::Edit
                                | UiaControlType::Button
                                | UiaControlType::Text
                                | UiaControlType::Group
                                | UiaControlType::List
                                | UiaControlType::ListItem
                        )
                })
                .count();
            let accessibility_tree_exposed = non_chrome_nodes >= 3;

            results.push(UiaWindowSnapshot {
                hwnd,
                process_id: pid,
                process_name: proc_name,
                executable_path: exe_path,
                window_title: title,
                class_name: cls,
                is_minimized,
                accessibility_tree_exposed,
                nodes,
            });
        }
        Ok(results)
    }

    /// 若窗口处于最小化状态，优先通过 `IUIAutomationWindowPattern::SetWindowVisualState(Normal)` 恢复。
    pub fn ensure_window_accessible(&self, hwnd: isize) -> Result<(), String> {
        if hwnd == 0 {
            return Err("目标窗口 HWND 为空".to_string());
        }
        let elem = self.element_from_handle(hwnd)?;
        if let Some(win_pat) = elem_get_pattern(&elem, UIA_WINDOW_PATTERN_ID, &IID_WINDOW_PATTERN) {
            unsafe {
                // get_CurrentWindowVisualState = slot 10 (0=Normal, 1=Maximized, 2=Minimized)
                let get_state: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
                    std::mem::transmute(vtable_slot(win_pat.raw(), 10));
                let mut state: i32 = 0;
                if get_state(win_pat.raw(), &mut state) >= 0 && state == 2 {
                    // SetWindowVisualState = slot 5
                    let set_state: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT =
                        std::mem::transmute(vtable_slot(win_pat.raw(), 5));
                    let _ = set_state(win_pat.raw(), 0);
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            }
        }
        unsafe {
            if IsIconic(hwnd as HWND) != 0 {
                ShowWindow(hwnd as HWND, SW_RESTORE);
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            SetForegroundWindow(hwnd as HWND);
        }
        Ok(())
    }

    /// 定位目标节点并优先通过 `IUIAutomationInvokePattern::Invoke` 触发单次点击（回退 `LegacyIAccessible::DoDefaultAction`）。
    pub fn invoke_node(&self, hwnd: isize, target: &UiaNodeInfo) -> Result<String, String> {
        let win_elem = self.element_from_handle(hwnd)?;
        let walker = self.control_view_walker()?;
        let elem = resolve_node_by_path(&walker, &win_elem, &target.node_id).ok_or_else(|| {
            format!(
                "无法通过 UIA 路径 {} 重新定位按钮 `{}`",
                target.node_id, target.name
            )
        })?;

        // 触发前再次复核可见性、启用状态与名称，防止 DOM 变化点错控件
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

        if let Some(inv) = elem_get_pattern(&elem, UIA_INVOKE_PATTERN_ID, &IID_INVOKE_PATTERN) {
            unsafe {
                // Invoke = slot 3
                let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                    std::mem::transmute(vtable_slot(inv.raw(), 3));
                let hr = f(inv.raw());
                if hr >= 0 {
                    return Ok("IUIAutomationInvokePattern::Invoke".to_string());
                }
            }
        }

        if let Some(leg) = elem_get_pattern(
            &elem,
            UIA_LEGACY_IACCESSIBLE_PATTERN_ID,
            &IID_LEGACY_PATTERN,
        ) {
            unsafe {
                // DoDefaultAction = slot 4
                let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                    std::mem::transmute(vtable_slot(leg.raw(), 4));
                let hr = f(leg.raw());
                if hr >= 0 {
                    return Ok("IUIAutomationLegacyIAccessiblePattern::DoDefaultAction".to_string());
                }
            }
        }

        Err(format!(
            "按钮 `{}` 不支持 InvokePattern 或 LegacyIAccessible::DoDefaultAction（严禁使用坐标盲点）",
            target.name
        ))
    }

    /// 定位已验证的空输入框，优先使用 `ValuePattern::SetValue`，不支持时使用受保护剪贴板粘贴，
    /// 聚焦后发送单次 Enter。
    pub fn submit_input_node(
        &self,
        hwnd: isize,
        target: &UiaNodeInfo,
        text: &str,
    ) -> Result<String, String> {
        let win_elem = self.element_from_handle(hwnd)?;
        let walker = self.control_view_walker()?;
        let elem = resolve_node_by_path(&walker, &win_elem, &target.node_id)
            .ok_or_else(|| format!("无法通过 UIA 路径 {} 重新定位输入框", target.node_id))?;

        if !elem_is_enabled(&elem) || elem_is_offscreen(&elem) {
            return Err("输入框当前不可用或不可见，已放弃自动输入".to_string());
        }

        // 输入前再次强校验输入框必须为空，绝不覆盖用户已经输入的内容
        let existing = read_element_text_value(&elem);
        if let Some(val) = existing {
            if !val.trim().is_empty() {
                return Err("输入框包含未发送内容，为避免覆盖用户输入已中止".to_string());
            }
        } else {
            return Err("无法可靠确认输入框为空，为安全起见放弃自动输入".to_string());
        }

        // 先聚焦输入框
        elem_set_focus(&elem)?;
        std::thread::sleep(std::time::Duration::from_millis(120));

        // 策略 1：优先使用 IUIAutomationValuePattern::SetValue
        let mut method = None;
        if let Some(val_pat) = elem_get_pattern(&elem, UIA_VALUE_PATTERN_ID, &IID_VALUE_PATTERN) {
            let read_only = value_pattern_is_read_only(&val_pat);
            if !read_only {
                let bstr = BstrGuard::from_str(text);
                unsafe {
                    // SetValue = slot 3
                    let f: unsafe extern "system" fn(*mut c_void, *mut u16) -> HRESULT =
                        std::mem::transmute(vtable_slot(val_pat.raw(), 3));
                    if f(val_pat.raw(), bstr.as_ptr()) >= 0 {
                        method = Some("IUIAutomationValuePattern::SetValue + Enter");
                    }
                }
            }
        }

        // 策略 2：若不支持 ValuePattern::SetValue，再尝试 LegacyIAccessible::SetValue
        if method.is_none() {
            if let Some(leg) = elem_get_pattern(
                &elem,
                UIA_LEGACY_IACCESSIBLE_PATTERN_ID,
                &IID_LEGACY_PATTERN,
            ) {
                let bstr = BstrGuard::from_str(text);
                unsafe {
                    // SetValue = slot 5
                    let f: unsafe extern "system" fn(*mut c_void, *mut u16) -> HRESULT =
                        std::mem::transmute(vtable_slot(leg.raw(), 5));
                    if f(leg.raw(), bstr.as_ptr()) >= 0 {
                        method = Some("IUIAutomationLegacyIAccessiblePattern::SetValue + Enter");
                    }
                }
            }
        }

        // 策略 3：受保护剪贴板粘贴（备份原剪贴板、粘贴、条件恢复）
        if method.is_none() {
            crate::uia::session::guarded_clipboard_paste(text)?;
            method = Some("UIA Focus + GuardedClipboardPaste + Enter");
        }

        std::thread::sleep(std::time::Duration::from_millis(120));
        // 聚焦确认后仅发送一次 Enter，绝不重复发送
        crate::uia::session::send_single_enter()?;
        Ok(method.unwrap_or("UIA Input + Enter").to_string())
    }
}

impl Drop for ComUiaSession {
    fn drop(&mut self) {
        // 先释放 COM 接口指针，再反初始化 COM
        let dummy = std::ptr::null_mut();
        let old = std::mem::replace(&mut self.automation.0, dummy);
        unsafe { com_release(old) };
        if self.initialized_com {
            unsafe { CoUninitialize() };
        }
    }
}

// =============================================================================
// 底层 COM 元素与 Pattern 辅助函数（全部对照 UIAutomationCore.dll 实测槽位）
// =============================================================================

fn elem_find_all(elem: &ComPtr, scope: i32, cond: &ComPtr) -> Result<ComPtr, String> {
    unsafe {
        // IUIAutomationElement::FindAll = slot 6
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
        // IUIAutomationElementArray::get_Length = slot 3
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
        // IUIAutomationElementArray::GetElement = slot 4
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
        // IUIAutomationTreeWalker::GetFirstChildElement = slot 4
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
        // IUIAutomationTreeWalker::GetNextSiblingElement = slot 6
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
        // SetFocus = slot 3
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
        // GetCurrentPattern = slot 16 -> returns IUnknown*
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
        // get_CurrentProcessId = slot 20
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
        // get_CurrentControlType = slot 21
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
    elem_bstr_prop(elem, 23) // CurrentName = slot 23
}

fn elem_is_enabled(elem: &ComPtr) -> bool {
    elem_bool_prop(elem, 28) // CurrentIsEnabled = slot 28
}

fn elem_automation_id(elem: &ComPtr) -> String {
    elem_bstr_prop(elem, 29) // CurrentAutomationId = slot 29
}

fn elem_class_name(elem: &ComPtr) -> String {
    elem_bstr_prop(elem, 30) // CurrentClassName = slot 30
}

fn elem_native_hwnd(elem: &ComPtr) -> isize {
    unsafe {
        // CurrentNativeWindowHandle = slot 36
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

fn elem_is_offscreen(elem: &ComPtr) -> bool {
    elem_bool_prop(elem, 38) // CurrentIsOffscreen = slot 38
}

fn elem_aria_role(elem: &ComPtr) -> String {
    elem_bstr_prop(elem, 45) // CurrentAriaRole = slot 45
}

fn value_pattern_current_value(pat: &ComPtr) -> Option<String> {
    unsafe {
        // get_CurrentValue = slot 4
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
        // get_CurrentIsReadOnly = slot 5
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(vtable_slot(pat.raw(), 5));
        let mut ro: i32 = 1;
        f(pat.raw(), &mut ro) >= 0 && ro != 0
    }
}

fn text_pattern_document_text(pat: &ComPtr, max_chars: i32) -> Option<String> {
    unsafe {
        // IUIAutomationTextPattern::get_DocumentRange = slot 7
        let get_range: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(vtable_slot(pat.raw(), 7));
        let mut range_ptr: *mut c_void = std::ptr::null_mut();
        if get_range(pat.raw(), &mut range_ptr) < 0 || range_ptr.is_null() {
            return None;
        }
        let range = ComPtr(range_ptr);
        // IUIAutomationTextRange::GetText = slot 12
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
        // get_CurrentValue = slot 8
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

fn walk_subtree(
    walker: &ComPtr,
    elem: &ComPtr,
    path: &str,
    depth: usize,
    max_depth: usize,
    max_nodes: usize,
    out: &mut Vec<UiaNodeInfo>,
) {
    if depth > max_depth || out.len() >= max_nodes {
        return;
    }

    let ct = UiaControlType::from_id(elem_control_type(elem));
    let name = elem_name(elem);
    let automation_id = elem_automation_id(elem);
    let class_name = elem_class_name(elem);
    let aria_role = elem_aria_role(elem);
    let is_enabled = elem_is_enabled(elem);
    let is_offscreen = elem_is_offscreen(elem);

    // 仅对交互或文本类控件探测 Pattern，保持遍历轻量快速
    let probe_patterns = matches!(
        ct,
        UiaControlType::Button
            | UiaControlType::Edit
            | UiaControlType::Document
            | UiaControlType::Custom
            | UiaControlType::Text
    );
    let (has_invoke, has_value, value_read_only, has_text, has_legacy, value) = if probe_patterns {
        let inv = elem_get_pattern(elem, UIA_INVOKE_PATTERN_ID, &IID_INVOKE_PATTERN).is_some();
        let vp = elem_get_pattern(elem, UIA_VALUE_PATTERN_ID, &IID_VALUE_PATTERN);
        let tp = if matches!(ct, UiaControlType::Edit | UiaControlType::Document) {
            elem_get_pattern(elem, UIA_TEXT_PATTERN_ID, &IID_TEXT_PATTERN)
        } else {
            None
        };
        let lp = elem_get_pattern(elem, UIA_LEGACY_IACCESSIBLE_PATTERN_ID, &IID_LEGACY_PATTERN);

        let ro = vp.as_ref().is_none_or(value_pattern_is_read_only);
        let val = vp
            .as_ref()
            .and_then(value_pattern_current_value)
            .or_else(|| tp.as_ref().and_then(|t| text_pattern_document_text(t, 256)))
            .or_else(|| lp.as_ref().and_then(legacy_pattern_current_value));

        (inv, vp.is_some(), ro, tp.is_some(), lp.is_some(), val)
    } else {
        (false, false, true, false, false, None)
    };

    out.push(UiaNodeInfo {
        node_id: path.to_string(),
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
    });

    if depth == max_depth || out.len() >= max_nodes {
        return;
    }

    let mut child_opt = walker_first_child(walker, elem);
    let mut child_idx = 0usize;
    while let Some(child) = child_opt {
        if out.len() >= max_nodes {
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
            out,
        );
        child_opt = walker_next_sibling(walker, &child);
        child_idx += 1;
    }
}

/// 按路径字符串（例如 `"0.2.1.4"`）沿着 `ControlViewWalker` 重新解析精确 COM 元素。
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
