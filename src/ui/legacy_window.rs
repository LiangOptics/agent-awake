//! 完整保留的原版经典 Win32 状态窗口（供 `--legacy-ui` 或 `--features legacy-ui` 随时一键回退）。

use crate::app_state::format_status_text;
use crate::commands::*;
use crate::models::StatusSnapshot;
use crate::platform_win::{wide, TrayIconSet};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateFontW, DeleteObject, DEFAULT_CHARSET, HFONT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, IsIconic, LoadCursorW,
    RegisterClassW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW,
    ShowWindow, CW_USEDEFAULT, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, ICON_BIG,
    ICON_SMALL, IDC_ARROW, SW_HIDE, SW_RESTORE, SW_SHOW, WM_CLOSE, WM_COMMAND, WM_SETFONT,
    WM_SETICON, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_MINIMIZEBOX, WS_OVERLAPPED,
    WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};

pub struct LegacyStatusWindow {
    hwnd: HWND,
    edit_hwnd: HWND,
    font: HFONT,
    last_text: String,
}

struct LegacyCtx {
    tray_hwnd: HWND,
}

impl LegacyStatusWindow {
    #[allow(clippy::missing_safety_doc)]
    pub unsafe fn create(
        hinstance: HINSTANCE,
        tray_hwnd: HWND,
        icons: &TrayIconSet,
        initial: &StatusSnapshot,
    ) -> Self {
        let status_class = wide("AgentAwakeLegacyStatusClass");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(legacy_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icons.app_big,
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: (5usize + 1) as _,
            lpszMenuName: std::ptr::null(),
            lpszClassName: status_class.as_ptr(),
        };
        RegisterClassW(&wc);

        let title = wide("Agent Awake — 智能防睡眠与自动续跑状态（经典界面）");
        let hwnd = CreateWindowExW(
            0,
            status_class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            620,
            490,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if !icons.app_big.is_null() {
            SendMessageW(
                hwnd,
                WM_SETICON,
                ICON_BIG as WPARAM,
                icons.app_big as LPARAM,
            );
        }
        if !icons.app_small.is_null() {
            SendMessageW(
                hwnd,
                WM_SETICON,
                ICON_SMALL as WPARAM,
                icons.app_small as LPARAM,
            );
        }

        let ctx = Box::into_raw(Box::new(LegacyCtx { tray_hwnd }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx as isize);

        let font_name = wide("Microsoft YaHei UI");
        let font = CreateFontW(
            -15,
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

        let edit_cls = wide("EDIT");
        let edit_hwnd = CreateWindowExW(
            0,
            edit_cls.as_ptr(),
            std::ptr::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_VSCROLL
                | ES_MULTILINE as u32
                | ES_READONLY as u32
                | ES_AUTOVSCROLL as u32,
            16,
            14,
            572,
            340,
            hwnd,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if !font.is_null() {
            SendMessageW(edit_hwnd, WM_SETFONT, font as WPARAM, 1);
        }

        let buttons: [(&str, usize, i32, i32, i32); 8] = [
            ("暂停/恢复防睡眠", CMD_TOGGLE_PAUSE, 16, 368, 134),
            ("自定义临时保持", CMD_HOLD_CUSTOM, 160, 368, 134),
            ("切换自动续跑", CMD_TOGGLE_AUTO_RESUME, 304, 368, 134),
            ("立即尝试恢复", CMD_RETRY_NOW, 448, 368, 140),
            ("切换睡眠策略", CMD_TOGGLE_MODE_AB, 16, 408, 134),
            ("新建定时任务", CMD_CREATE_RESUME, 160, 408, 134),
            ("清除日志", CMD_CLEAR_LOGS, 304, 408, 134),
            ("打开日志文件", CMD_OPEN_LOG, 448, 408, 140),
        ];
        let btn_cls = wide("BUTTON");
        for (label, cmd_id, x, y, w) in buttons {
            let text_w = wide(label);
            let hbtn = CreateWindowExW(
                0,
                btn_cls.as_ptr(),
                text_w.as_ptr(),
                WS_CHILD | WS_VISIBLE,
                x,
                y,
                w,
                30,
                hwnd,
                cmd_id as _,
                hinstance,
                std::ptr::null(),
            );
            if !font.is_null() {
                SendMessageW(hbtn, WM_SETFONT, font as WPARAM, 1);
            }
        }

        let text = format_status_text(initial);
        let text_w = wide(&text);
        SetWindowTextW(edit_hwnd, text_w.as_ptr());

        Self {
            hwnd,
            edit_hwnd,
            font,
            last_text: text,
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    #[allow(clippy::missing_safety_doc)]
    pub unsafe fn show_and_focus(&self) {
        if IsIconic(self.hwnd) != 0 {
            ShowWindow(self.hwnd, SW_RESTORE);
        } else {
            ShowWindow(self.hwnd, SW_SHOW);
        }
        SetForegroundWindow(self.hwnd);
    }

    #[allow(clippy::missing_safety_doc)]
    pub unsafe fn update(&mut self, snap: &StatusSnapshot) {
        let text = format_status_text(snap);
        if text != self.last_text {
            let w = wide(&text);
            SetWindowTextW(self.edit_hwnd, w.as_ptr());
            self.last_text = text;
        }
    }

    #[allow(clippy::missing_safety_doc)]
    pub unsafe fn destroy(&mut self) {
        if !self.hwnd.is_null() {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut LegacyCtx;
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
            self.hwnd = std::ptr::null_mut();
            if !ptr.is_null() {
                let _ = Box::from_raw(ptr);
            }
        }
        if !self.font.is_null() {
            DeleteObject(self.font as _);
            self.font = std::ptr::null_mut();
        }
    }
}

unsafe extern "system" fn legacy_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut LegacyCtx;
    if !ptr.is_null() {
        let ctx = &*ptr;
        match msg {
            WM_CLOSE => {
                ShowWindow(hwnd, SW_HIDE);
                return 0;
            }
            WM_COMMAND => {
                SendMessageW(ctx.tray_hwnd, WM_COMMAND, wparam, lparam);
                return 0;
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
