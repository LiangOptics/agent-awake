//! Windows 平台层：开机自启动、专属高清应用/托盘图标、系统托盘菜单、原生通知与 DWM 窗口主题属性。
//! 本模块保持原有托盘、通知、自启动与电源唤醒广播行为 100% 不变。

use crate::app_state::{active_pending_resumes, format_temp_hold_remaining, has_retryable_resume};
use crate::commands::*;
use crate::models::{EffectivePowerState, QuotaWaitMode, StatusSnapshot, TrayColor};
use std::path::Path;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO,
    NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    SetForegroundWindow, TrackPopupMenu, HICON, ICONINFO, MF_CHECKED, MF_GRAYED, MF_SEPARATOR,
    MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_USER,
};
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
use winreg::RegKey;

pub const WM_TRAY_CALLBACK: u32 = WM_USER + 100;

pub const APP_ICON_64_RGBA: &[u8] = include_bytes!("../assets/app-icon-64.rgba");
pub const APP_ICON_32_RGBA: &[u8] = include_bytes!("../assets/app-icon-32.rgba");

/// 开机自启动管理（`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AgentAwake`）。
pub mod autostart {
    use super::*;
    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "AgentAwake";

    pub fn is_enabled() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN_KEY, KEY_READ)
            .and_then(|k| k.get_value::<String, _>(VALUE_NAME))
            .is_ok()
    }

    pub fn set_enabled(enabled: bool, app_exe: &Path) -> std::io::Result<()> {
        let (key, _) =
            RegKey::predef(HKEY_CURRENT_USER).create_subkey_with_flags(RUN_KEY, KEY_WRITE)?;
        if enabled {
            key.set_value(
                VALUE_NAME,
                &format!("\"{}\" --background", app_exe.display()),
            )
        } else {
            match key.delete_value(VALUE_NAME) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        }
    }
}

static DPI_INIT: OnceLock<()> = OnceLock::new();

/// 启用 Per-Monitor DPI v2 感知，保证 100%/125%/150%/200% 缩放下均清晰锐利。
pub fn enable_dpi_awareness() {
    DPI_INIT.get_or_init(|| unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let lib_w = wide("user32.dll");
        let m = LoadLibraryW(lib_w.as_ptr());
        if !m.is_null() {
            if let Some(f) = GetProcAddress(m, c"SetProcessDpiAwarenessContext".as_ptr().cast()) {
                let func: unsafe extern "system" fn(isize) -> i32 = std::mem::transmute(f);
                func(-4); // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
            }
        }
    });
}

/// 获取指定窗口当前 DPI（失败时回退到 96）。
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn get_window_dpi(hwnd: HWND) -> u32 {
    unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let lib_w = wide("user32.dll");
        let m = LoadLibraryW(lib_w.as_ptr());
        if !m.is_null() {
            if let Some(f) = GetProcAddress(m, c"GetDpiForWindow".as_ptr().cast()) {
                let func: unsafe extern "system" fn(HWND) -> u32 = std::mem::transmute(f);
                let dpi = func(hwnd);
                if dpi >= 96 {
                    return dpi;
                }
            }
        }
    }
    96
}

/// 通过 Windows 11 DWM 设置深/浅色标题栏、标题栏颜色融合与原生圆角（旧系统自动静默忽略）。
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn apply_dwm_window_style(
    hwnd: HWND,
    dark: bool,
    caption_rgb: (u8, u8, u8),
    text_rgb: (u8, u8, u8),
) {
    unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let lib_w = wide("dwmapi.dll");
        let m = LoadLibraryW(lib_w.as_ptr());
        if m.is_null() {
            return;
        }
        let Some(f) = GetProcAddress(m, c"DwmSetWindowAttribute".as_ptr().cast()) else {
            return;
        };
        let set_attr: unsafe extern "system" fn(HWND, u32, *const core::ffi::c_void, u32) -> i32 =
            std::mem::transmute(f);

        // DWMWA_USE_IMMERSIVE_DARK_MODE = 20
        let dark_val: i32 = if dark { 1 } else { 0 };
        let _ = set_attr(
            hwnd,
            20,
            &dark_val as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );

        // DWMWA_WINDOW_CORNER_PREFERENCE = 33 (DWMWCP_ROUND = 2)
        let corner: i32 = 2;
        let _ = set_attr(
            hwnd,
            33,
            &corner as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );

        // DWMWA_CAPTION_COLOR = 35 (COLORREF = 0x00BBGGRR)
        let cap_color: u32 =
            (caption_rgb.0 as u32) | ((caption_rgb.1 as u32) << 8) | ((caption_rgb.2 as u32) << 16);
        let _ = set_attr(
            hwnd,
            35,
            &cap_color as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );

        // DWMWA_TEXT_COLOR = 36
        let txt_color: u32 =
            (text_rgb.0 as u32) | ((text_rgb.1 as u32) << 8) | ((text_rgb.2 as u32) << 16);
        let _ = set_attr(
            hwnd,
            36,
            &txt_color as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn copy_wide_fixed<const N: usize>(src: &str, dst: &mut [u16; N]) {
    dst.fill(0);
    for (i, unit) in src.encode_utf16().take(N.saturating_sub(1)).enumerate() {
        dst[i] = unit;
    }
}

/// 窗口图标与四态系统托盘图标集。
pub struct TrayIconSet {
    pub app_big: HICON,
    pub app_small: HICON,
    pub green: HICON,
    pub gray: HICON,
    pub yellow: HICON,
    pub red: HICON,
}

impl TrayIconSet {
    pub fn create() -> Self {
        Self {
            app_big: create_icon_from_rgba(64, APP_ICON_64_RGBA, None, 1.0),
            app_small: create_icon_from_rgba(32, APP_ICON_32_RGBA, None, 1.0),
            green: create_icon_from_rgba(32, APP_ICON_32_RGBA, Some((34, 197, 94)), 1.0),
            gray: create_icon_from_rgba(32, APP_ICON_32_RGBA, Some((148, 163, 184)), 0.80),
            yellow: create_icon_from_rgba(32, APP_ICON_32_RGBA, Some((245, 158, 11)), 1.0),
            red: create_icon_from_rgba(32, APP_ICON_32_RGBA, Some((239, 68, 68)), 1.0),
        }
    }

    pub fn get(&self, color: TrayColor) -> HICON {
        match color {
            TrayColor::Green => self.green,
            TrayColor::Gray => self.gray,
            TrayColor::Yellow => self.yellow,
            TrayColor::Red => self.red,
        }
    }
}

impl Drop for TrayIconSet {
    fn drop(&mut self) {
        unsafe {
            for icon in [
                self.app_big,
                self.app_small,
                self.green,
                self.gray,
                self.yellow,
                self.red,
            ] {
                if !icon.is_null() {
                    DestroyIcon(icon);
                }
            }
        }
    }
}

/// 从内嵌的高清 RGBA 像素数据生成 32 位 ARGB Win32 图标，并可选叠加右下角抗锯齿状态角标。
pub fn create_icon_from_rgba(
    size: i32,
    rgba: &[u8],
    badge_rgb: Option<(u8, u8, u8)>,
    brightness: f32,
) -> HICON {
    let expected = (size * size * 4) as usize;
    if rgba.len() != expected {
        return std::ptr::null_mut();
    }

    unsafe {
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size;
        bmi.bmiHeader.biHeight = -size;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let hdc = GetDC(std::ptr::null_mut());
        let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let color_bmp: HBITMAP = CreateDIBSection(
            hdc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            std::ptr::null_mut(),
            0,
        );
        ReleaseDC(std::ptr::null_mut(), hdc);
        if color_bmp.is_null() || bits_ptr.is_null() {
            return std::ptr::null_mut();
        }

        let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, expected);
        let badge_cx = size as f32 * 0.775;
        let badge_cy = size as f32 * 0.775;
        let badge_inner_r = size as f32 * 0.142;
        let badge_outer_r = size as f32 * 0.198;

        for y in 0..size {
            for x in 0..size {
                let idx = ((y * size + x) * 4) as usize;
                let mut r = (rgba[idx] as f32 * brightness).clamp(0.0, 255.0);
                let mut g = (rgba[idx + 1] as f32 * brightness).clamp(0.0, 255.0);
                let mut b = (rgba[idx + 2] as f32 * brightness).clamp(0.0, 255.0);
                let mut a = rgba[idx + 3] as f32 / 255.0;

                if let Some((br, bg, bb)) = badge_rgb {
                    let dx = x as f32 - badge_cx;
                    let dy = y as f32 - badge_cy;
                    let dist = (dx * dx + dy * dy).sqrt();

                    if dist < badge_outer_r + 0.8 {
                        let ring_cov = ((badge_outer_r + 0.8 - dist) / 1.6).clamp(0.0, 1.0);
                        let (sr, sg, sb, sa) = if dist < badge_inner_r + 0.7 {
                            let dot_cov = ((badge_inner_r + 0.7 - dist) / 1.4).clamp(0.0, 1.0);
                            (
                                10.0 * (1.0 - dot_cov) + br as f32 * dot_cov,
                                15.0 * (1.0 - dot_cov) + bg as f32 * dot_cov,
                                28.0 * (1.0 - dot_cov) + bb as f32 * dot_cov,
                                ring_cov,
                            )
                        } else {
                            (10.0, 15.0, 28.0, ring_cov)
                        };
                        let out_a = sa + a * (1.0 - sa);
                        if out_a > 0.001 {
                            r = (sr * sa + r * a * (1.0 - sa)) / out_a;
                            g = (sg * sa + g * a * (1.0 - sa)) / out_a;
                            b = (sb * sa + b * a * (1.0 - sa)) / out_a;
                            a = out_a;
                        }
                    }
                }

                let a_u8 = (a * 255.0).round().clamp(0.0, 255.0) as u8;
                if a_u8 == 0 {
                    pixels[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                } else {
                    let af = a_u8 as f32 / 255.0;
                    pixels[idx] = (b * af).round().clamp(0.0, 255.0) as u8;
                    pixels[idx + 1] = (g * af).round().clamp(0.0, 255.0) as u8;
                    pixels[idx + 2] = (r * af).round().clamp(0.0, 255.0) as u8;
                    pixels[idx + 3] = a_u8;
                }
            }
        }

        let mask_bmp = CreateBitmap(size, size, 1, 1, std::ptr::null());
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&info);
        DeleteObject(color_bmp as _);
        DeleteObject(mask_bmp as _);
        icon
    }
}

#[allow(clippy::missing_safety_doc)]
pub unsafe fn add_tray_icon(tray_hwnd: HWND, icon: HICON, tip: &str) {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = tray_hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY_CALLBACK;
    nid.hIcon = icon;
    copy_wide_fixed(tip, &mut nid.szTip);
    Shell_NotifyIconW(NIM_ADD, &nid);
}

#[allow(clippy::missing_safety_doc)]
pub unsafe fn update_tray_icon(tray_hwnd: HWND, icon: HICON, tip: &str) {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = tray_hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_ICON | NIF_TIP;
    nid.hIcon = icon;
    copy_wide_fixed(tip, &mut nid.szTip);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
}

#[allow(clippy::missing_safety_doc)]
pub unsafe fn remove_tray_icon(tray_hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = tray_hwnd;
    nid.uID = 1;
    Shell_NotifyIconW(NIM_DELETE, &nid);
}

#[allow(clippy::missing_safety_doc)]
pub unsafe fn send_tray_toast(tray_hwnd: HWND, toast: &ToastMessage) {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = tray_hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = match toast.level {
        ToastLevel::Info => NIIF_INFO,
        ToastLevel::Warn => NIIF_WARNING,
        ToastLevel::Error => NIIF_ERROR,
    };
    copy_wide_fixed(&toast.title, &mut nid.szInfoTitle);
    copy_wide_fixed(&toast.body, &mut nid.szInfo);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
}

/// 弹出完整原版 Win32 系统托盘右键菜单（菜单项与命令 ID 与旧版 100% 一致）。
#[allow(clippy::missing_safety_doc)]
pub unsafe fn show_tray_context_menu(tray_hwnd: HWND, snap: &StatusSnapshot) {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }

    let add_item = |id: usize, label: &str, flags: u32| {
        let w = wide(label);
        AppendMenuW(menu, flags, id, w.as_ptr());
    };
    let add_sep = || {
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
    };

    let has_pending = !active_pending_resumes(snap).is_empty();
    let can_retry = has_retryable_resume(snap);

    let state_header = match snap.effective_power_state {
        EffectivePowerState::PowerRequestFailed => format!(
            "当前电源状态：电源请求失败（{}）",
            snap.power_request_error.as_deref().unwrap_or("未知错误")
        ),
        _ => format!("当前电源状态：{}", snap.effective_power_state.label_zh()),
    };
    add_item(0, &state_header, MF_STRING | MF_GRAYED);
    add_item(CMD_OPEN_STATUS, "查看状态窗口", MF_STRING);
    add_sep();
    if snap.manual_hold_until.is_some() {
        let lbl = format!(
            "取消临时保持唤醒（剩余 {}）",
            format_temp_hold_remaining(snap)
        );
        add_item(CMD_HOLD_CANCEL, &lbl, MF_STRING | MF_CHECKED);
    } else {
        add_item(
            CMD_HOLD_CUSTOM,
            "临时保持唤醒（自定义小时数）...",
            MF_STRING,
        );
    }
    add_item(
        CMD_TOGGLE_PAUSE,
        "暂停防睡眠",
        MF_STRING | if snap.power_paused { MF_CHECKED } else { 0 },
    );
    add_sep();
    add_item(
        CMD_TOGGLE_AUTO_RESUME,
        "启用 Desktop UIA 自动续跑",
        MF_STRING
            | if snap.auto_resume_enabled {
                MF_CHECKED
            } else {
                0
            },
    );
    add_item(
        0,
        "运行模式：Desktop UIA 自动续跑（无 CLI / 无 Fork）",
        MF_STRING | MF_GRAYED,
    );
    add_item(CMD_CREATE_RESUME, "新建自动唤醒与恢复任务...", MF_STRING);
    add_item(
        CMD_MANAGE_PENDING,
        "管理待恢复任务（定位 / 绑定 / 单条操作）...",
        MF_STRING | if has_pending { 0 } else { MF_GRAYED },
    );
    add_item(
        CMD_CANCEL_PENDING,
        "取消全部待恢复任务",
        MF_STRING | if has_pending { 0 } else { MF_GRAYED },
    );
    add_item(
        CMD_RETRY_NOW,
        "立即尝试 UIA 恢复",
        MF_STRING | if can_retry { 0 } else { MF_GRAYED },
    );
    add_sep();
    add_item(
        CMD_MODE_ENERGY,
        "睡眠策略：节能睡眠（允许睡眠 + 定时唤醒）",
        MF_STRING
            | if snap.quota_wait_mode == QuotaWaitMode::EnergySaving {
                MF_CHECKED
            } else {
                0
            },
    );
    add_item(
        CMD_MODE_RELIABLE,
        "睡眠策略：保持唤醒（不休眠，允许息屏）",
        MF_STRING
            | if snap.quota_wait_mode == QuotaWaitMode::ReliableResume {
                MF_CHECKED
            } else {
                0
            },
    );
    add_sep();
    add_item(
        CMD_TOGGLE_AUTOSTART,
        "开机自启动",
        MF_STRING
            | if autostart::is_enabled() {
                MF_CHECKED
            } else {
                0
            },
    );
    add_item(CMD_OPEN_LOG, "打开日志文件", MF_STRING);
    add_item(CMD_CLEAR_LOGS, "清除日志...", MF_STRING);
    add_sep();
    add_item(CMD_EXIT, "退出 Agent Awake", MF_STRING);

    let mut pt: POINT = std::mem::zeroed();
    GetCursorPos(&mut pt);
    SetForegroundWindow(tray_hwnd);
    TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        tray_hwnd,
        std::ptr::null::<RECT>(),
    );
    DestroyMenu(menu);
}
