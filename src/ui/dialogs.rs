//! 轻量级纯原生 Win32 模态弹窗：
//! 1. 自定义临时保持唤醒小时数弹窗（1–24 整数输入、实时校验错误提示、默认 1 小时）
//! 2. 清除日志二次确认弹窗（严格展示不删除项与「取消 / 确认清除」按钮）

use crate::platform_win::{get_window_dpi, wide};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateFontW, DeleteObject, DEFAULT_CHARSET};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, LoadCursorW,
    PostQuitMessage, RegisterClassW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowTextW, ShowWindow, TranslateMessage, BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, ES_NUMBER,
    GWLP_USERDATA, IDC_ARROW, MSG, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WM_CLOSE, WM_COMMAND,
    WM_KEYDOWN, WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE,
};

const ID_BTN_OK: usize = 2001;
const ID_BTN_CANCEL: usize = 2002;
const ID_EDIT_HOURS: usize = 2003;
const ID_STATIC_ERR: usize = 2004;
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
