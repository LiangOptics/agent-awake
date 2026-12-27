//! 轻量级纯原生 Win32 模态弹窗：
//! 1. 自定义临时保持唤醒小时数弹窗（1–24 整数输入、实时校验错误提示、默认 1 小时）
//! 2. 清除日志二次确认弹窗（严格展示不删除项与「取消 / 确认清除」按钮）
//! 3. 待恢复任务独立管理弹窗（支持多任务查看详情、定位目标会话、手动绑定当前会话确认、单条立即尝试恢复、单条取消）

use crate::models::{
    format_local_hm_input, format_local_time, now, parse_user_schedule_time, ManualResumeDraft,
    PendingResume, ResumeClientKind,
};
use crate::platform_win::{get_window_dpi, wide};
use crate::uia::{
    adapter_for, is_synthetic_placeholder_title, AppIdentityVerdict, SessionLockState, UiaBackend,
    WindowsUiaBackend,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateFontW, DeleteObject, DEFAULT_CHARSET};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, LoadCursorW, MessageBoxW,
    PostQuitMessage, RegisterClassW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowTextW, ShowWindow, TranslateMessage, BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, ES_AUTOVSCROLL,
    ES_MULTILINE, ES_NUMBER, ES_READONLY, GWLP_USERDATA, IDC_ARROW, IDYES, MB_ICONINFORMATION,
    MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_YESNO, MSG, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW,
    WM_CLOSE, WM_COMMAND, WM_KEYDOWN, WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const ID_BTN_OK: usize = 2001;
const ID_BTN_CANCEL: usize = 2002;
const ID_EDIT_HOURS: usize = 2003;
const ID_STATIC_ERR: usize = 2004;
const ID_LIST_TASKS: usize = 2101;
const ID_EDIT_DETAIL: usize = 2102;
const ID_BTN_LOCATE: usize = 2103;
const ID_BTN_BIND: usize = 2104;
const ID_BTN_RETRY_ONE: usize = 2105;
const ID_BTN_CANCEL_ONE: usize = 2106;
const ID_BTN_CLOSE_MGR: usize = 2107;
const ID_RADIO_CODEX: usize = 2201;
const ID_RADIO_AGY: usize = 2202;
const ID_BTN_CAPTURE_CUR: usize = 2203;
const ID_EDIT_SESSION_TITLE: usize = 2204;
const ID_EDIT_PROJECT: usize = 2205;
const ID_EDIT_START_TIME: usize = 2206;
const ID_BTN_QUICK_15M: usize = 2207;
const ID_BTN_QUICK_1H: usize = 2208;
const ID_BTN_QUICK_3H: usize = 2209;
const ID_STATIC_CREATE_MSG: usize = 2210;
const ID_BTN_CREATE_OK: usize = 2211;
const ID_BTN_CREATE_CANCEL: usize = 2212;
const BS_AUTORADIOBUTTON_U32: u32 = 0x0009;
const BM_GETCHECK_U32: u32 = 0x00F0;
const BM_SETCHECK_U32: u32 = 0x00F1;
const BST_CHECKED_L: isize = 1;
const WS_GROUP_U32: u32 = 0x0002_0000;
const LB_ADDSTRING: u32 = 0x0180;
const LB_SETCURSEL: u32 = 0x0186;
const LB_GETCURSEL: u32 = 0x0188;
const LBS_NOTIFY: u32 = 0x0001;
const LBN_SELCHANGE: usize = 1;
const VK_RETURN_W: WPARAM = 0x0D;
const VK_ESCAPE_W: WPARAM = 0x1B;

/// 校验临时保持小时数输入（严格仅允许 1–24 的整数）。
pub fn parse_temp_hold_hours_input(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入 1 到 24 之间的整数小时数。".to_string());
    }
    match trimmed.parse::<u32>() {
        Ok(h) if (1..=24).contains(&h) => Ok(h),
        _ => Err("输入无效：仅支持输入 1–24 之间的整数小时数。".to_string()),
    }
}

struct HoursDialogState {
    edit_hwnd: HWND,
    err_hwnd: HWND,
    result: Option<u32>,
    done: bool,
}

/// 弹出简洁的自定义小时数设置窗口（1–24 整数，默认 1 小时，无效输入显示明确提示）。
#[allow(clippy::missing_safety_doc)]
pub unsafe fn show_temp_hold_hours_dialog(parent: HWND) -> Option<u32> {
    let hinstance = GetModuleHandleW(std::ptr::null());
    let cls_name = wide("AgentAwakeTempHoldDlgClass");
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(hours_dlg_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: std::ptr::null_mut(),
        hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
        hbrBackground: (15usize + 1) as _, // COLOR_3DFACE + 1
        lpszMenuName: std::ptr::null(),
        lpszClassName: cls_name.as_ptr(),
    };
    RegisterClassW(&wc);

    let dpi = if !parent.is_null() {
        get_window_dpi(parent)
    } else {
        96
    };
    let s = |v: i32| ((v as f32) * (dpi as f32 / 96.0)).round() as i32;

    let dlg_w = s(370);
    let dlg_h = s(205);
    let (x, y) = center_pos(parent, dlg_w, dlg_h);

    let title = wide("临时保持唤醒设置");
    let hwnd = CreateWindowExW(
        0,
        cls_name.as_ptr(),
        title.as_ptr(),
        WS_POPUP | WS_CAPTION | WS_SYSMENU,
        x,
        y,
        dlg_w,
        dlg_h,
        parent,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );
    if hwnd.is_null() {
        return None;
    }

    let font_name = wide("Microsoft YaHei UI");
    let font = CreateFontW(
        -s(14),
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        0,
        0,
        font_name.as_ptr(),
    );

    let static_cls = wide("STATIC");
    let edit_cls = wide("EDIT");
    let btn_cls = wide("BUTTON");

    let lbl_text = wide(
        "请输入保持系统唤醒的小时数（1–24 的整数）：\r\n仅禁止系统睡眠，默认允许显示器正常息屏。",
    );
    let h_lbl = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        lbl_text.as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(18),
        s(14),
        s(328),
        s(40),
        hwnd,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );

    let default_val = wide("1");
    let h_edit = CreateWindowExW(
        0,
        edit_cls.as_ptr(),
        default_val.as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL as u32 | ES_NUMBER as u32,
        s(18),
        s(62),
        s(110),
        s(28),
        hwnd,
        ID_EDIT_HOURS as _,
        hinstance,
        std::ptr::null(),
    );

    let unit_text = wide("小时（范围：1 – 24）");
    let h_unit = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        unit_text.as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(138),
        s(66),
        s(190),
        s(24),
        hwnd,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );

    let empty_w = wide("");
    let h_err = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        empty_w.as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(18),
        s(96),
        s(328),
        s(24),
        hwnd,
        ID_STATIC_ERR as _,
        hinstance,
        std::ptr::null(),
    );

    let cancel_w = wide("取消");
    let h_cancel = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        cancel_w.as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        s(164),
        s(128),
        s(84),
        s(30),
        hwnd,
        ID_BTN_CANCEL as _,
        hinstance,
        std::ptr::null(),
    );

    let ok_w = wide("确认");
    let h_ok = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        ok_w.as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        s(258),
        s(128),
        s(84),
        s(30),
        hwnd,
        ID_BTN_OK as _,
        hinstance,
        std::ptr::null(),
    );

    if !font.is_null() {
        for ctrl in [h_lbl, h_edit, h_unit, h_err, h_cancel, h_ok] {
            SendMessageW(ctrl, WM_SETFONT, font as WPARAM, 1);
        }
    }

    let state = Box::into_raw(Box::new(HoursDialogState {
        edit_hwnd: h_edit,
        err_hwnd: h_err,
        result: None,
        done: false,
    }));
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);

    if !parent.is_null() {
        EnableWindow(parent, 0);
    }
    ShowWindow(hwnd, SW_SHOW);
    SetForegroundWindow(hwnd);
    SetFocus(h_edit);

    let mut msg: MSG = std::mem::zeroed();
    while !(*state).done && GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
        if msg.message == WM_KEYDOWN {
            if msg.wParam == VK_RETURN_W {
                SendMessageW(hwnd, WM_COMMAND, ID_BTN_OK, 0);
                continue;
            }
            if msg.wParam == VK_ESCAPE_W {
                SendMessageW(hwnd, WM_COMMAND, ID_BTN_CANCEL, 0);
                continue;
            }
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    let result = (*state).result;
    if !parent.is_null() {
        EnableWindow(parent, 1);
        SetForegroundWindow(parent);
    }
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    DestroyWindow(hwnd);
    if !font.is_null() {
        DeleteObject(font as _);
    }
    let _ = Box::from_raw(state);
    result
}

unsafe extern "system" fn hours_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HoursDialogState;
    if !ptr.is_null() {
        let st = &mut *ptr;
        match msg {
            WM_CLOSE => {
                st.result = None;
                st.done = true;
                return 0;
            }
            WM_COMMAND => {
                let cmd = wparam & 0xFFFF;
                if cmd == ID_BTN_OK {
                    let mut buf = [0u16; 64];
                    let len = GetWindowTextW(st.edit_hwnd, buf.as_mut_ptr(), buf.len() as i32);
                    let raw = if len > 0 {
                        String::from_utf16_lossy(&buf[..len as usize])
                    } else {
                        String::new()
                    };
                    match parse_temp_hold_hours_input(&raw) {
                        Ok(hours) => {
                            st.result = Some(hours);
                            st.done = true;
                        }
                        Err(err) => {
                            let w = wide(&err);
                            SetWindowTextW(st.err_hwnd, w.as_ptr());
                            SetFocus(st.edit_hwnd);
                        }
                    }
                    return 0;
                } else if cmd == ID_BTN_CANCEL {
                    st.result = None;
                    st.done = true;
                    return 0;
                }
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

struct ConfirmDialogState {
    confirmed: bool,
    done: bool,
}

/// 弹出清除日志二次确认框（严格呈现不删除清单及「取消 / 确认清除」按钮）。
#[allow(clippy::missing_safety_doc)]
pub unsafe fn show_clear_logs_confirm_dialog(parent: HWND) -> bool {
    let hinstance = GetModuleHandleW(std::ptr::null());
    let cls_name = wide("AgentAwakeClearLogsDlgClass");
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(confirm_dlg_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: std::ptr::null_mut(),
        hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
        hbrBackground: (15usize + 1) as _,
        lpszMenuName: std::ptr::null(),
        lpszClassName: cls_name.as_ptr(),
    };
    RegisterClassW(&wc);

    let dpi = if !parent.is_null() {
        get_window_dpi(parent)
    } else {
        96
    };
    let s = |v: i32| ((v as f32) * (dpi as f32 / 96.0)).round() as i32;

    let dlg_w = s(390);
    let dlg_h = s(270);
    let (x, y) = center_pos(parent, dlg_w, dlg_h);

    let title = wide("清除日志");
    let hwnd = CreateWindowExW(
        0,
        cls_name.as_ptr(),
        title.as_ptr(),
        WS_POPUP | WS_CAPTION | WS_SYSMENU,
        x,
        y,
        dlg_w,
        dlg_h,
        parent,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );
    if hwnd.is_null() {
        return false;
    }

    let font_name = wide("Microsoft YaHei UI");
    let font = CreateFontW(
        -s(14),
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        0,
        0,
        font_name.as_ptr(),
    );

    let static_cls = wide("STATIC");
    let btn_cls = wide("BUTTON");

    let body = wide(
        "确定要清除 Agent Awake 的历史日志吗？\r\n\r\n此操作不会删除：\r\n- 任务状态；\r\n- 用户配置；\r\n- 会话标识；\r\n- 自动续跑计划；\r\n- 睡眠策略。",
    );
    let h_lbl = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        body.as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(20),
        s(16),
        s(344),
        s(164),
        hwnd,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );

    let cancel_w = wide("取消");
    let h_cancel = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        cancel_w.as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        s(166),
        s(190),
        s(90),
        s(30),
        hwnd,
        ID_BTN_CANCEL as _,
        hinstance,
        std::ptr::null(),
    );

    let ok_w = wide("确认清除");
    let h_ok = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        ok_w.as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        s(266),
        s(190),
        s(96),
        s(30),
        hwnd,
        ID_BTN_OK as _,
        hinstance,
        std::ptr::null(),
    );

    if !font.is_null() {
        for ctrl in [h_lbl, h_cancel, h_ok] {
            SendMessageW(ctrl, WM_SETFONT, font as WPARAM, 1);
        }
    }

    let state = Box::into_raw(Box::new(ConfirmDialogState {
        confirmed: false,
        done: false,
    }));
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);

    if !parent.is_null() {
        EnableWindow(parent, 0);
    }
    ShowWindow(hwnd, SW_SHOW);
    SetForegroundWindow(hwnd);
    SetFocus(h_cancel);

    let mut msg: MSG = std::mem::zeroed();
    while !(*state).done && GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
        if msg.message == WM_KEYDOWN && msg.wParam == VK_ESCAPE_W {
            SendMessageW(hwnd, WM_COMMAND, ID_BTN_CANCEL, 0);
            continue;
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    let confirmed = (*state).confirmed;
    if !parent.is_null() {
        EnableWindow(parent, 1);
        SetForegroundWindow(parent);
    }
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    DestroyWindow(hwnd);
    if !font.is_null() {
        DeleteObject(font as _);
    }
    let _ = Box::from_raw(state);
    let _ = PostQuitMessage;
    confirmed
}

unsafe extern "system" fn confirm_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ConfirmDialogState;
    if !ptr.is_null() {
        let st = &mut *ptr;
        match msg {
            WM_CLOSE => {
                st.confirmed = false;
                st.done = true;
                return 0;
            }
            WM_COMMAND => {
                let cmd = wparam & 0xFFFF;
                if cmd == ID_BTN_OK {
                    st.confirmed = true;
                    st.done = true;
                    return 0;
                } else if cmd == ID_BTN_CANCEL {
                    st.confirmed = false;
                    st.done = true;
                    return 0;
                }
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn center_pos(parent: HWND, w: i32, h: i32) -> (i32, i32) {
    if !parent.is_null() {
        let mut rc: RECT = std::mem::zeroed();
        if GetWindowRect(parent, &mut rc) != 0 {
            let cx = rc.left + (rc.right - rc.left - w) / 2;
            let cy = rc.top + (rc.bottom - rc.top - h) / 2;
            return (cx.max(20), cy.max(20));
        }
    }
    let sw = GetSystemMetrics(SM_CXSCREEN);
    let sh = GetSystemMetrics(SM_CYSCREEN);
    (((sw - w) / 2).max(20), ((sh - h) / 2).max(20))
}

/// 待恢复任务独立管理弹窗返回的单条任务操作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingTaskDialogAction {
    Locate(String),
    BindCurrent(String),
    Retry(String),
    CancelOne(String),
}

struct PendingManagerState {
    tasks: Vec<PendingResume>,
    list_hwnd: HWND,
    detail_hwnd: HWND,
    action: Option<PendingTaskDialogAction>,
    done: bool,
}

fn format_pending_list_row(rec: &PendingResume, idx: usize) -> String {
    let title = rec
        .bound_session_title
        .as_deref()
        .or(rec.target_session_title.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&rec.minimal_context);
    let proj = rec.target_project_name.as_deref().unwrap_or("-");
    let bound = if rec.manual_binding_confirmed {
        " [已绑定]"
    } else {
        ""
    };
    format!(
        "{}. [{}] {} | 项目: {} | {}{}",
        idx + 1,
        rec.client.display_zh(),
        title,
        proj,
        rec.status.label_zh(),
        bound
    )
}

fn format_pending_detail_text(rec: &PendingResume) -> String {
    let title = rec
        .bound_session_title
        .as_deref()
        .or(rec.target_session_title.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&rec.minimal_context);
    let mut s = String::new();
    s.push_str(&format!("应用类型：{}\r\n", rec.client.display_zh()));
    s.push_str(&format!("任务 ID：{}\r\n", rec.id));
    s.push_str(&format!("Thread / Session ID：{}\r\n", rec.session_id));
    s.push_str(&format!(
        "目标会话标题：{}{}\r\n",
        title,
        if rec.manual_binding_confirmed {
            "（已由用户手动确认绑定）"
        } else {
            ""
        }
    ));
    s.push_str(&format!(
        "所属项目：{}\r\n",
        rec.target_project_name.as_deref().unwrap_or("未识别")
    ));
    s.push_str(&format!(
        "工作目录：{}\r\n",
        if rec.cwd.trim().is_empty() {
            "未记录"
        } else {
            &rec.cwd
        }
    ));
    s.push_str(&format!(
        "当前状态：{} ({})\r\n",
        rec.status.label_zh(),
        rec.status.code_str()
    ));
    s.push_str(&format!(
        "预计恢复时间：{}（来源：{}）\r\n",
        format_local_time(rec.next_attempt_at),
        rec.reset_time_source.label_zh()
    ));
    s.push_str(&format!(
        "本地只读复查次数：{} 次 | 续跑重试：{}/{}\r\n",
        rec.uia_recheck_count, rec.retry_count, rec.max_retries
    ));
    if !rec.target_message_fingerprints.is_empty() {
        s.push_str(&format!(
            "任务消息指纹：{}\r\n",
            rec.target_message_fingerprints.join(" / ")
        ));
    }
    if let Some(v) = &rec.last_verification_summary {
        s.push_str(&format!("最近四态核验：{v}\r\n"));
    }
    if let Some(ui) = &rec.last_observed_ui_state {
        s.push_str(&format!("最近界面状态：{ui}\r\n"));
    }
    if let Some(err) = &rec.last_error {
        s.push_str(&format!("最近诊断说明：{err}\r\n"));
    }
    s
}

/// 弹出轻量级纯原生 Win32「待恢复任务管理」模态窗口，支持对 2+ 条任务逐条查看详情、定位、手动绑定当前会话、立即尝试恢复或单独取消。
#[allow(clippy::missing_safety_doc)]
pub unsafe fn show_pending_tasks_manager_dialog(
    parent: HWND,
    tasks: Vec<PendingResume>,
) -> Option<PendingTaskDialogAction> {
    if tasks.is_empty() {
        let msg = wide("当前没有待恢复任务。");
        let cap = wide("Agent Awake — 管理待恢复任务");
        MessageBoxW(
            parent,
            msg.as_ptr(),
            cap.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        );
        return None;
    }

    let hinstance = GetModuleHandleW(std::ptr::null());
    let cls_name = wide("AgentAwakePendingMgrDlgClass");
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(pending_mgr_dlg_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: std::ptr::null_mut(),
        hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
        hbrBackground: (15usize + 1) as _,
        lpszMenuName: std::ptr::null(),
        lpszClassName: cls_name.as_ptr(),
    };
    RegisterClassW(&wc);

    let dpi = if !parent.is_null() {
        get_window_dpi(parent)
    } else {
        96
    };
    let s = |v: i32| ((v as f32) * (dpi as f32 / 96.0)).round() as i32;

    let dlg_w = s(680);
    let dlg_h = s(515);
    let (x, y) = center_pos(parent, dlg_w, dlg_h);

    let title = wide("管理待恢复任务（查看详情 / 定位会话 / 手动绑定 / 单条操作）");
    let hwnd = CreateWindowExW(
        0,
        cls_name.as_ptr(),
        title.as_ptr(),
        WS_POPUP | WS_CAPTION | WS_SYSMENU,
        x,
        y,
        dlg_w,
        dlg_h,
        parent,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );
    if hwnd.is_null() {
        return None;
    }

    let font_name = wide("Microsoft YaHei UI");
    let font = CreateFontW(
        -s(13),
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        0,
        0,
        font_name.as_ptr(),
    );

    let static_cls = wide("STATIC");
    let list_cls = wide("LISTBOX");
    let edit_cls = wide("EDIT");
    let btn_cls = wide("BUTTON");

    let lbl1_w = wide("待恢复任务列表（选择单条任务进行操作，互不影响）：");
    let h_lbl1 = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        lbl1_w.as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(16),
        s(12),
        s(636),
        s(20),
        hwnd,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );

    let h_list = CreateWindowExW(
        0,
        list_cls.as_ptr(),
        std::ptr::null(),
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_VSCROLL | WS_TABSTOP | LBS_NOTIFY,
        s(16),
        s(36),
        s(636),
        s(124),
        hwnd,
        ID_LIST_TASKS as _,
        hinstance,
        std::ptr::null(),
    );

    let lbl2_w = wide("所选任务详情与四态核验诊断：");
    let h_lbl2 = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        lbl2_w.as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(16),
        s(166),
        s(636),
        s(20),
        hwnd,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );

    let h_detail = CreateWindowExW(
        0,
        edit_cls.as_ptr(),
        std::ptr::null(),
        WS_CHILD
            | WS_VISIBLE
            | WS_BORDER
            | WS_VSCROLL
            | ES_MULTILINE as u32
            | ES_AUTOVSCROLL as u32
            | ES_READONLY as u32,
        s(16),
        s(190),
        s(636),
        s(220),
        hwnd,
        ID_EDIT_DETAIL as _,
        hinstance,
        std::ptr::null(),
    );

    let btn_y = s(424);
    let btn_h = s(32);
    let b_locate = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("定位目标会话").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        s(16),
        btn_y,
        s(118),
        btn_h,
        hwnd,
        ID_BTN_LOCATE as _,
        hinstance,
        std::ptr::null(),
    );
    let b_bind = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("绑定当前会话").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        s(142),
        btn_y,
        s(118),
        btn_h,
        hwnd,
        ID_BTN_BIND as _,
        hinstance,
        std::ptr::null(),
    );
    let b_retry = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("立即尝试恢复").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        s(268),
        btn_y,
        s(118),
        btn_h,
        hwnd,
        ID_BTN_RETRY_ONE as _,
        hinstance,
        std::ptr::null(),
    );
    let b_cancel_one = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("取消该任务").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        s(394),
        btn_y,
        s(106),
        btn_h,
        hwnd,
        ID_BTN_CANCEL_ONE as _,
        hinstance,
        std::ptr::null(),
    );
    let b_close = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("关闭").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        s(564),
        btn_y,
        s(88),
        btn_h,
        hwnd,
        ID_BTN_CLOSE_MGR as _,
        hinstance,
        std::ptr::null(),
    );

    if !font.is_null() {
        for ctrl in [
            h_lbl1,
            h_list,
            h_lbl2,
            h_detail,
            b_locate,
            b_bind,
            b_retry,
            b_cancel_one,
            b_close,
        ] {
            SendMessageW(ctrl, WM_SETFONT, font as WPARAM, 1);
        }
    }

    for (idx, rec) in tasks.iter().enumerate() {
        let row_w = wide(&format_pending_list_row(rec, idx));
        SendMessageW(h_list, LB_ADDSTRING, 0, row_w.as_ptr() as LPARAM);
    }
    SendMessageW(h_list, LB_SETCURSEL, 0, 0);
    let first_detail = wide(&format_pending_detail_text(&tasks[0]));
    SetWindowTextW(h_detail, first_detail.as_ptr());

    let state = Box::into_raw(Box::new(PendingManagerState {
        tasks,
        list_hwnd: h_list,
        detail_hwnd: h_detail,
        action: None,
        done: false,
    }));
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);

    if !parent.is_null() {
        EnableWindow(parent, 0);
    }
    ShowWindow(hwnd, SW_SHOW);
    SetForegroundWindow(hwnd);
    SetFocus(h_list);

    let mut msg: MSG = std::mem::zeroed();
    while !(*state).done && GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
        if msg.message == WM_KEYDOWN && msg.wParam == VK_ESCAPE_W {
            SendMessageW(hwnd, WM_COMMAND, ID_BTN_CLOSE_MGR, 0);
            continue;
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    let action = (*state).action.clone();
    if !parent.is_null() {
        EnableWindow(parent, 1);
        SetForegroundWindow(parent);
    }
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    DestroyWindow(hwnd);
    if !font.is_null() {
        DeleteObject(font as _);
    }
    let _ = Box::from_raw(state);
    action
}

unsafe extern "system" fn pending_mgr_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PendingManagerState;
    if !ptr.is_null() {
        let st = &mut *ptr;
        match msg {
            WM_CLOSE => {
                st.action = None;
                st.done = true;
                return 0;
            }
            WM_COMMAND => {
                let cmd = wparam & 0xFFFF;
                let notify = (wparam >> 16) & 0xFFFF;
                if cmd == ID_LIST_TASKS && notify == LBN_SELCHANGE {
                    let sel = SendMessageW(st.list_hwnd, LB_GETCURSEL, 0, 0);
                    if sel >= 0 && (sel as usize) < st.tasks.len() {
                        let txt = wide(&format_pending_detail_text(&st.tasks[sel as usize]));
                        SetWindowTextW(st.detail_hwnd, txt.as_ptr());
                    }
                    return 0;
                }
                let sel = SendMessageW(st.list_hwnd, LB_GETCURSEL, 0, 0);
                let selected = if sel >= 0 && (sel as usize) < st.tasks.len() {
                    Some(&st.tasks[sel as usize])
                } else {
                    None
                };

                match cmd {
                    ID_BTN_LOCATE => {
                        if let Some(rec) = selected {
                            st.action = Some(PendingTaskDialogAction::Locate(rec.id.clone()));
                            st.done = true;
                        }
                        return 0;
                    }
                    ID_BTN_BIND => {
                        if let Some(rec) = selected {
                            if confirm_bind_current_session(hwnd, rec) {
                                st.action =
                                    Some(PendingTaskDialogAction::BindCurrent(rec.id.clone()));
                                st.done = true;
                            }
                        }
                        return 0;
                    }
                    ID_BTN_RETRY_ONE => {
                        if let Some(rec) = selected {
                            st.action = Some(PendingTaskDialogAction::Retry(rec.id.clone()));
                            st.done = true;
                        }
                        return 0;
                    }
                    ID_BTN_CANCEL_ONE => {
                        if let Some(rec) = selected {
                            let title = rec
                                .bound_session_title
                                .as_deref()
                                .or(rec.target_session_title.as_deref())
                                .unwrap_or(&rec.minimal_context);
                            let prompt = wide(&format!(
                                "确定仅取消这一条待恢复任务吗？（不影响其他待恢复任务）\r\n\r\n应用：{}\r\n会话标题：{}\r\nThread ID：{}",
                                rec.client.display_zh(),
                                title,
                                rec.session_id
                            ));
                            let cap = wide("确认取消单个待恢复任务");
                            if MessageBoxW(
                                hwnd,
                                prompt.as_ptr(),
                                cap.as_ptr(),
                                MB_YESNO | MB_ICONQUESTION,
                            ) == IDYES
                            {
                                st.action =
                                    Some(PendingTaskDialogAction::CancelOne(rec.id.clone()));
                                st.done = true;
                            }
                        }
                        return 0;
                    }
                    ID_BTN_CLOSE_MGR => {
                        st.action = None;
                        st.done = true;
                        return 0;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// 在真正绑定当前会话前，通过只读 UIA 捕获当前打开的会话并弹窗要求用户核对新旧信息后明确确认。
unsafe fn confirm_bind_current_session(parent: HWND, rec: &PendingResume) -> bool {
    let backend = WindowsUiaBackend;
    if let SessionLockState::Locked { reason } | SessionLockState::Unknown { reason } =
        backend.check_session_unlocked()
    {
        let m = wide(&format!("桌面未解锁，无法读取当前会话：\r\n{reason}"));
        let c = wide("绑定当前会话失败");
        MessageBoxW(parent, m.as_ptr(), c.as_ptr(), MB_OK | MB_ICONWARNING);
        return false;
    }

    let adapter = adapter_for(rec.client);
    let windows = match backend.inspect_app_windows(rec.client) {
        Ok(w) => w,
        Err(err) => {
            let m = wide(&format!("读取当前应用界面失败：\r\n{err}"));
            let c = wide("绑定当前会话失败");
            MessageBoxW(parent, m.as_ptr(), c.as_ptr(), MB_OK | MB_ICONWARNING);
            return false;
        }
    };
    let Some(win) = windows.iter().find(|w| {
        matches!(
            adapter.identify_application(w),
            AppIdentityVerdict::Confirmed { .. }
        ) && w.accessibility_tree_exposed
    }) else {
        let m = wide(&format!(
            "未检测到已打开且可读的 {} 窗口。\r\n请先打开 {} 并切换到目标对话后再试。",
            adapter.app_name(),
            adapter.app_name()
        ));
        let c = wide("未找到目标应用窗口");
        MessageBoxW(parent, m.as_ptr(), c.as_ptr(), MB_OK | MB_ICONWARNING);
        return false;
    };

    let capture = adapter.capture_active_session(win);
    let Some(cur_title) = capture.current_session_title.as_deref() else {
        let m = wide(
            "未能从当前打开窗口识别到具体的会话标题。\r\n请先在目标应用中点开对应的历史对话，再点击「绑定当前会话」。",
        );
        let c = wide("无法识别当前会话标题");
        MessageBoxW(parent, m.as_ptr(), c.as_ptr(), MB_OK | MB_ICONWARNING);
        return false;
    };

    let old_title = rec
        .bound_session_title
        .as_deref()
        .or(rec.target_session_title.as_deref())
        .unwrap_or(&rec.minimal_context);

    let prompt = format!(
        "请仔细核对以下信息，确认将旧待恢复任务绑定到当前打开的会话：\r\n\r\n\
         【原待恢复任务】\r\n\
         - 应用：{}\r\n\
         - Thread ID：{}\r\n\
         - 原记录标题：{}\r\n\
         - 原记录项目：{}\r\n\r\n\
         【当前界面捕获到的活动会话】\r\n\
         - 窗口：0x{:X} ({}) / 进程：{}\r\n\
         - 当前会话标题：{}\r\n\
         - 项目线索：{}\r\n\
         - 当前生成状态：{}\r\n\r\n\
         确认绑定后将立即重新执行四态身份核验，绝不向其他会话误发内容。是否确认绑定？",
        rec.client.display_zh(),
        rec.session_id,
        old_title,
        rec.target_project_name.as_deref().unwrap_or("未记录"),
        capture.hwnd,
        capture.window_title,
        capture.process_name,
        cur_title,
        capture.project_hint.as_deref().unwrap_or("未识别"),
        if capture.is_generating {
            "正在生成中"
        } else {
            "空闲/已暂停"
        }
    );
    let m = wide(&prompt);
    let c = wide("确认绑定当前会话");
    MessageBoxW(parent, m.as_ptr(), c.as_ptr(), MB_YESNO | MB_ICONQUESTION) == IDYES
}

struct CreateResumeDialogState {
    radio_agy: HWND,
    edit_title: HWND,
    edit_project: HWND,
    edit_time: HWND,
    msg_hwnd: HWND,
    captured_fingerprints: Vec<String>,
    captured_window_title: Option<String>,
    captured_app_path: Option<String>,
    captured_for_client: Option<ResumeClientKind>,
    result: Option<ManualResumeDraft>,
    done: bool,
}

unsafe fn read_window_text(hwnd: HWND, max_chars: usize) -> String {
    let mut buf = vec![0u16; max_chars.max(64)];
    let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    if len > 0 {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        String::new()
    }
}

unsafe fn selected_client(st: &CreateResumeDialogState) -> ResumeClientKind {
    if SendMessageW(st.radio_agy, BM_GETCHECK_U32, 0, 0) == BST_CHECKED_L {
        ResumeClientKind::AntigravityDesktop
    } else {
        ResumeClientKind::Codex
    }
}

/// 弹出纯原生 Win32「新建自动唤醒与恢复任务」模态弹窗。
/// 支持选择目标应用、一键读取当前打开会话、快捷时间按钮以及自定义启动时间。
#[allow(clippy::missing_safety_doc)]
pub unsafe fn show_create_resume_task_dialog(parent: HWND) -> Option<ManualResumeDraft> {
    let hinstance = GetModuleHandleW(std::ptr::null());
    let cls_name = wide("AgentAwakeCreateResumeDlgClass");
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(create_resume_dlg_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: std::ptr::null_mut(),
        hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
        hbrBackground: (15usize + 1) as _,
        lpszMenuName: std::ptr::null(),
        lpszClassName: cls_name.as_ptr(),
    };
    RegisterClassW(&wc);

    let dpi = if !parent.is_null() {
        get_window_dpi(parent)
    } else {
        96
    };
    let s = |v: i32| ((v as f32) * (dpi as f32 / 96.0)).round() as i32;

    let dlg_w = s(560);
    let dlg_h = s(420);
    let (x, y) = center_pos(parent, dlg_w, dlg_h);

    let title = wide("新建自动唤醒与恢复任务");
    let hwnd = CreateWindowExW(
        0,
        cls_name.as_ptr(),
        title.as_ptr(),
        WS_POPUP | WS_CAPTION | WS_SYSMENU,
        x,
        y,
        dlg_w,
        dlg_h,
        parent,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );
    if hwnd.is_null() {
        return None;
    }

    let font_name = wide("Microsoft YaHei UI");
    let font = CreateFontW(
        -s(13),
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        0,
        0,
        font_name.as_ptr(),
    );

    let static_cls = wide("STATIC");
    let edit_cls = wide("EDIT");
    let btn_cls = wide("BUTTON");

    let lbl_app = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        wide("目标应用：").as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(18),
        s(18),
        s(90),
        s(22),
        hwnd,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );
    let radio_codex = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("OpenAI Codex Desktop").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_GROUP_U32 | BS_AUTORADIOBUTTON_U32,
        s(18),
        s(42),
        s(175),
        s(24),
        hwnd,
        ID_RADIO_CODEX as _,
        hinstance,
        std::ptr::null(),
    );
    let radio_agy = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("Google Antigravity Desktop").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTORADIOBUTTON_U32,
        s(200),
        s(42),
        s(198),
        s(24),
        hwnd,
        ID_RADIO_AGY as _,
        hinstance,
        std::ptr::null(),
    );
    SendMessageW(radio_codex, BM_SETCHECK_U32, BST_CHECKED_L as WPARAM, 0);

    let btn_capture = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("读取当前打开会话").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        s(404),
        s(38),
        s(128),
        s(30),
        hwnd,
        ID_BTN_CAPTURE_CUR as _,
        hinstance,
        std::ptr::null(),
    );

    let lbl_title = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        wide("目标会话标题（必填，用于精准匹配并防发错对话）：").as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(18),
        s(82),
        s(514),
        s(20),
        hwnd,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );
    let edit_title = CreateWindowExW(
        0,
        edit_cls.as_ptr(),
        wide("").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL as u32,
        s(18),
        s(106),
        s(514),
        s(28),
        hwnd,
        ID_EDIT_SESSION_TITLE as _,
        hinstance,
        std::ptr::null(),
    );

    let lbl_proj = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        wide("所属项目（可选，同名对话消歧用）：").as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(18),
        s(146),
        s(514),
        s(20),
        hwnd,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );
    let edit_project = CreateWindowExW(
        0,
        edit_cls.as_ptr(),
        wide("").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL as u32,
        s(18),
        s(170),
        s(514),
        s(28),
        hwnd,
        ID_EDIT_PROJECT as _,
        hinstance,
        std::ptr::null(),
    );

    let lbl_time = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        wide("启动时间（必填）：").as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(18),
        s(210),
        s(200),
        s(20),
        hwnd,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );
    let default_time = format_local_hm_input(now() + 1800.0);
    let edit_time = CreateWindowExW(
        0,
        edit_cls.as_ptr(),
        wide(&default_time).as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL as u32,
        s(18),
        s(234),
        s(248),
        s(28),
        hwnd,
        ID_EDIT_START_TIME as _,
        hinstance,
        std::ptr::null(),
    );
    let btn_15m = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("+15分钟").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        s(276),
        s(234),
        s(80),
        s(28),
        hwnd,
        ID_BTN_QUICK_15M as _,
        hinstance,
        std::ptr::null(),
    );
    let btn_1h = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("+1小时").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        s(364),
        s(234),
        s(80),
        s(28),
        hwnd,
        ID_BTN_QUICK_1H as _,
        hinstance,
        std::ptr::null(),
    );
    let btn_3h = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("+3小时").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        s(452),
        s(234),
        s(80),
        s(28),
        hwnd,
        ID_BTN_QUICK_3H as _,
        hinstance,
        std::ptr::null(),
    );

    let lbl_hint = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        wide(
            "支持格式：YYYY-MM-DD HH:MM、HH:MM（今日已过则顺延次日）或 +30m / +2h / 45分钟。\r\n\
             节能模式下将同步创建 Windows 定时唤醒计划任务（WakeToRun），精确按设定时间触发。",
        )
        .as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(18),
        s(268),
        s(514),
        s(36),
        hwnd,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );

    let lbl_msg = CreateWindowExW(
        0,
        static_cls.as_ptr(),
        wide("").as_ptr(),
        WS_CHILD | WS_VISIBLE,
        s(18),
        s(308),
        s(514),
        s(32),
        hwnd,
        ID_STATIC_CREATE_MSG as _,
        hinstance,
        std::ptr::null(),
    );

    let btn_cancel = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("取消").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        s(318),
        s(346),
        s(88),
        s(32),
        hwnd,
        ID_BTN_CREATE_CANCEL as _,
        hinstance,
        std::ptr::null(),
    );
    let btn_ok = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        wide("创建定时任务").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        s(414),
        s(346),
        s(118),
        s(32),
        hwnd,
        ID_BTN_CREATE_OK as _,
        hinstance,
        std::ptr::null(),
    );

    if !font.is_null() {
        for ctrl in [
            lbl_app,
            radio_codex,
            radio_agy,
            btn_capture,
            lbl_title,
            edit_title,
            lbl_proj,
            edit_project,
            lbl_time,
            edit_time,
            btn_15m,
            btn_1h,
            btn_3h,
            lbl_hint,
            lbl_msg,
            btn_cancel,
            btn_ok,
        ] {
            SendMessageW(ctrl, WM_SETFONT, font as WPARAM, 1);
        }
    }

    let state = Box::into_raw(Box::new(CreateResumeDialogState {
        radio_agy,
        edit_title,
        edit_project,
        edit_time,
        msg_hwnd: lbl_msg,
        captured_fingerprints: Vec::new(),
        captured_window_title: None,
        captured_app_path: None,
        captured_for_client: None,
        result: None,
        done: false,
    }));
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);

    if !parent.is_null() {
        EnableWindow(parent, 0);
    }
    ShowWindow(hwnd, SW_SHOW);
    SetForegroundWindow(hwnd);
    SetFocus(edit_title);

    let mut msg: MSG = std::mem::zeroed();
    while !(*state).done && GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
        if msg.message == WM_KEYDOWN {
            if msg.wParam == VK_RETURN_W {
                SendMessageW(hwnd, WM_COMMAND, ID_BTN_CREATE_OK, 0);
                continue;
            }
            if msg.wParam == VK_ESCAPE_W {
                SendMessageW(hwnd, WM_COMMAND, ID_BTN_CREATE_CANCEL, 0);
                continue;
            }
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    let result = (*state).result.take();
    if !parent.is_null() {
        EnableWindow(parent, 1);
        SetForegroundWindow(parent);
    }
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    DestroyWindow(hwnd);
    if !font.is_null() {
        DeleteObject(font as _);
    }
    let _ = Box::from_raw(state);
    result
}

unsafe extern "system" fn create_resume_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CreateResumeDialogState;
    if !ptr.is_null() {
        let st = &mut *ptr;
        match msg {
            WM_CLOSE => {
                st.result = None;
                st.done = true;
                return 0;
            }
            WM_COMMAND => {
                let cmd = wparam & 0xFFFF;
                match cmd {
                    ID_BTN_QUICK_15M => {
                        let w = wide(&format_local_hm_input(now() + 900.0));
                        SetWindowTextW(st.edit_time, w.as_ptr());
                        SetWindowTextW(st.msg_hwnd, wide("已设为 15 分钟后启动。").as_ptr());
                        return 0;
                    }
                    ID_BTN_QUICK_1H => {
                        let w = wide(&format_local_hm_input(now() + 3600.0));
                        SetWindowTextW(st.edit_time, w.as_ptr());
                        SetWindowTextW(st.msg_hwnd, wide("已设为 1 小时后启动。").as_ptr());
                        return 0;
                    }
                    ID_BTN_QUICK_3H => {
                        let w = wide(&format_local_hm_input(now() + 10_800.0));
                        SetWindowTextW(st.edit_time, w.as_ptr());
                        SetWindowTextW(st.msg_hwnd, wide("已设为 3 小时后启动。").as_ptr());
                        return 0;
                    }
                    ID_BTN_CAPTURE_CUR => {
                        let client = selected_client(st);
                        let backend = WindowsUiaBackend;
                        if let SessionLockState::Locked { reason }
                        | SessionLockState::Unknown { reason } = backend.check_session_unlocked()
                        {
                            let w = wide(&format!("桌面未解锁，无法读取会话：{reason}"));
                            SetWindowTextW(st.msg_hwnd, w.as_ptr());
                            return 0;
                        }
                        let adapter = adapter_for(client);
                        let wins = match backend.inspect_app_windows(client) {
                            Ok(w) => w,
                            Err(err) => {
                                let w = wide(&format!("读取窗口失败：{err}"));
                                SetWindowTextW(st.msg_hwnd, w.as_ptr());
                                return 0;
                            }
                        };
                        let Some(win) = wins.iter().find(|w| {
                            matches!(
                                adapter.identify_application(w),
                                AppIdentityVerdict::Confirmed { .. }
                            ) && w.accessibility_tree_exposed
                        }) else {
                            let w = wide(&format!(
                                "未检测到已打开且可读的 {} 窗口，请先打开对应对话或手动填写标题。",
                                adapter.app_name()
                            ));
                            SetWindowTextW(st.msg_hwnd, w.as_ptr());
                            return 0;
                        };
                        let cap = adapter.capture_active_session(win);
                        if let Some(cur_title) = cap
                            .current_session_title
                            .as_deref()
                            .filter(|t| !t.trim().is_empty() && !is_synthetic_placeholder_title(t))
                        {
                            SetWindowTextW(st.edit_title, wide(cur_title).as_ptr());
                            if let Some(ref proj) = cap.project_hint {
                                SetWindowTextW(st.edit_project, wide(proj).as_ptr());
                            }
                            st.captured_fingerprints = cap.message_fingerprints;
                            st.captured_window_title = Some(cap.window_title);
                            st.captured_app_path = Some(cap.executable_path);
                            st.captured_for_client = Some(client);
                            let tip = format!(
                                "已成功读取当前 {} 会话（{}）。请核对时间后点击「创建定时任务」。",
                                adapter.app_name(),
                                cap.project_hint.as_deref().unwrap_or("未识别项目")
                            );
                            SetWindowTextW(st.msg_hwnd, wide(&tip).as_ptr());
                        } else {
                            SetWindowTextW(
                                st.msg_hwnd,
                                wide("未能识别到当前对话标题，请确保已打开具体对话或手动输入。")
                                    .as_ptr(),
                            );
                        }
                        return 0;
                    }
                    ID_BTN_CREATE_OK => {
                        let client = selected_client(st);
                        let title_raw = read_window_text(st.edit_title, 512);
                        let title = title_raw.trim();
                        if title.is_empty() {
                            SetWindowTextW(
                                st.msg_hwnd,
                                wide("错误：请填写目标会话标题（或点击「读取当前打开会话」）。")
                                    .as_ptr(),
                            );
                            SetFocus(st.edit_title);
                            return 0;
                        }
                        if is_synthetic_placeholder_title(title) {
                            SetWindowTextW(
                                st.msg_hwnd,
                                wide("错误：请填写具体的对话标题，不能使用 ChatGPT / Codex 等通用名。")
                                    .as_ptr(),
                            );
                            SetFocus(st.edit_title);
                            return 0;
                        }

                        let time_raw = read_window_text(st.edit_time, 128);
                        let scheduled_at = match parse_user_schedule_time(&time_raw, now()) {
                            Ok(ts) => ts,
                            Err(err) => {
                                SetWindowTextW(st.msg_hwnd, wide(&format!("错误：{err}")).as_ptr());
                                SetFocus(st.edit_time);
                                return 0;
                            }
                        };

                        let proj_raw = read_window_text(st.edit_project, 256);
                        let project_name =
                            (!proj_raw.trim().is_empty()).then(|| proj_raw.trim().to_string());
                        let use_captured = st.captured_for_client == Some(client);

                        st.result = Some(ManualResumeDraft {
                            client,
                            scheduled_at,
                            session_title: title.to_string(),
                            project_name,
                            cwd: None,
                            session_id: None,
                            message_fingerprints: if use_captured {
                                st.captured_fingerprints.clone()
                            } else {
                                Vec::new()
                            },
                            window_title: if use_captured {
                                st.captured_window_title.clone()
                            } else {
                                None
                            },
                            app_path: if use_captured {
                                st.captured_app_path.clone()
                            } else {
                                None
                            },
                            manual_binding_confirmed: true,
                        });
                        st.done = true;
                        return 0;
                    }
                    ID_BTN_CREATE_CANCEL => {
                        st.result = None;
                        st.done = true;
                        return 0;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
