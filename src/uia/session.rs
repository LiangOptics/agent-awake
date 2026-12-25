//! 交互用户会话锁屏检测、全局 UIA 操作互斥锁、用户操作防干扰检测与受保护剪贴板/单次 Enter 辅助模块。
//!
//! 严格安全限制：
//! - 绝不尝试绕过 Windows 锁屏，绝不自动输入 Windows PIN / 密码；
//! - 全局 UIA 操作互斥锁确保同一时间仅一个应用执行窗口前置/剪贴板/键盘操作；
//! - 发送键盘/剪贴板输入前检查用户空闲时间与前台窗口句柄，发现焦点变化立即停止输入；
//! - 剪贴板粘贴前必先备份原文本，且仅在粘贴后剪贴板仍等于本程序写入文本时才恢复。

use crate::system::NamedMutexGuard;
use crate::uia::types::SessionLockState;
use std::sync::atomic::{AtomicBool, Ordering};

pub const UIA_GLOBAL_MUTEX_NAME: &str = r"Local\AgentAwake_UIA_GlobalOp_Mutex";

static IN_PROC_UIA_BUSY: AtomicBool = AtomicBool::new(false);

/// 跨线程 + 跨进程全局 UIA 操作互斥守卫（防止 Codex 与 Antigravity 同时抢占窗口、焦点与剪贴板）。
pub struct UiaOperationGuard {
    _os_mutex: Option<NamedMutexGuard>,
}

impl UiaOperationGuard {
    pub fn try_acquire() -> Result<Self, String> {
        if IN_PROC_UIA_BUSY
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Err(
                "另一个 UIA 续跑操作正在执行中，为防桌面操作冲突已延后本轮执行".to_string(),
            );
        }
        let os_mutex = NamedMutexGuard::try_acquire(UIA_GLOBAL_MUTEX_NAME, 0);
        if os_mutex.is_none() {
            IN_PROC_UIA_BUSY.store(false, Ordering::Release);
            return Err(
                "检测到其他 Agent Awake 进程正在持有全局 UIA 操作锁，已延后执行".to_string(),
            );
        }
        Ok(Self {
            _os_mutex: os_mutex,
        })
    }
}

impl Drop for UiaOperationGuard {
    fn drop(&mut self) {
        IN_PROC_UIA_BUSY.store(false, Ordering::Release);
    }
}

/// 查询用户距离上次鼠标/键盘输入的空闲毫秒数（`GetLastInputInfo`）。
#[cfg(windows)]
pub fn user_idle_ms() -> Option<u32> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    unsafe {
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut info) == 0 {
            return None;
        }
        let now_tick = GetTickCount();
        Some(now_tick.wrapping_sub(info.dwTime))
    }
}

#[cfg(not(windows))]
pub fn user_idle_ms() -> Option<u32> {
    Some(60_000)
}

/// 判断用户是否在最近 `threshold_ms` 毫秒内主动操作过键鼠（用于避免抢占正在打字/点击的用户）。
pub fn is_user_actively_interacting_ms(threshold_ms: u32) -> bool {
    user_idle_ms().is_some_and(|idle| idle < threshold_ms)
}

/// 检查指定 HWND 当前是否为前台活动窗口（发送 Enter/粘贴前必须复核焦点未漂移）。
#[cfg(windows)]
pub fn is_foreground_window(hwnd: isize) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    if hwnd == 0 {
        return false;
    }
    unsafe { GetForegroundWindow() == hwnd as HWND }
}

#[cfg(not(windows))]
pub fn is_foreground_window(_hwnd: isize) -> bool {
    true
}

/// 将目标窗口安全激活至前台（处理 Windows 11 后台进程前台锁限制，绝不绕过锁屏）。
#[cfg(windows)]
pub fn activate_window_foreground(hwnd: isize) -> Result<(), String> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
        IsIconic, SetForegroundWindow, ShowWindow, ASFW_ANY, SW_RESTORE,
    };

    if hwnd == 0 {
        return Err("目标窗口 HWND 为空".to_string());
    }

    let target = hwnd as HWND;
    unsafe {
        if IsIconic(target) != 0 {
            ShowWindow(target, SW_RESTORE);
            std::thread::sleep(std::time::Duration::from_millis(250));
        }

        for attempt in 0..3 {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = BringWindowToTop(target);
            let _ = SetForegroundWindow(target);
            if GetForegroundWindow() == target {
                return Ok(());
            }

            let fg_hwnd = GetForegroundWindow();
            let fg_tid = if !fg_hwnd.is_null() {
                GetWindowThreadProcessId(fg_hwnd, std::ptr::null_mut())
            } else {
                0
            };
            let target_tid = GetWindowThreadProcessId(target, std::ptr::null_mut());
            let cur_tid = GetCurrentThreadId();

            let attached_fg =
                fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
            let attached_target = target_tid != 0
                && target_tid != cur_tid
                && target_tid != fg_tid
                && AttachThreadInput(cur_tid, target_tid, 1) != 0;

            let _ = BringWindowToTop(target);
            let _ = SetForegroundWindow(target);

            if attached_target {
                let _ = AttachThreadInput(cur_tid, target_tid, 0);
            }
            if attached_fg {
                let _ = AttachThreadInput(cur_tid, fg_tid, 0);
            }

            if GetForegroundWindow() == target {
                return Ok(());
            }
            if attempt < 2 {
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
        }
    }

    if is_foreground_window(hwnd) {
        Ok(())
    } else {
        Err("无法将目标窗口激活至前台（可能被 Windows 前台锁或全屏/系统窗口阻止），已安全中止自动输入".to_string())
    }
}

#[cfg(not(windows))]
pub fn activate_window_foreground(_hwnd: isize) -> Result<(), String> {
    Ok(())
}

/// 通过 Win32 `SendInput(KEYEVENTF_UNICODE)` 向已确认前台聚焦的输入框逐字键入 Unicode 文本。
#[cfg(windows)]
pub fn send_unicode_text(expected_hwnd: isize, text: &str) -> Result<(), String> {
    if !is_foreground_window(expected_hwnd) {
        return Err("键入 Unicode 文本前检测到前台窗口焦点已变化，立即中止输入".to_string());
    }
    if text.is_empty() {
        return Ok(());
    }
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    };

    let mut inputs = Vec::with_capacity(text.encode_utf16().count() * 2);
    for code_unit in text.encode_utf16() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: code_unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: code_unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }

    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err(format!(
            "SendInput(KEYEVENTF_UNICODE) 未完整发送 ({sent}/{})",
            inputs.len()
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn send_unicode_text(_expected_hwnd: isize, _text: &str) -> Result<(), String> {
    Ok(())
}

/// 检测当前 Windows 交互会话是否处于解锁状态。
#[cfg(windows)]
pub fn check_session_unlocked_windows() -> SessionLockState {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ACCESS_DENIED};
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION,
    };
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
    };

    let mut wts_locked: Option<bool> = None;
    unsafe {
        let mut buf: *mut u16 = std::ptr::null_mut();
        let mut bytes: u32 = 0;
        let ok = WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf,
            &mut bytes,
        );
        if ok != 0 && !buf.is_null() && (bytes as usize) >= std::mem::size_of::<WTSINFOEXW>() {
            let info = &*(buf as *const WTSINFOEXW);
            if info.Level == 1 {
                let flags = info.Data.WTSInfoExLevel1.SessionFlags;
                if flags == 0 {
                    wts_locked = Some(true);
                } else if flags == 1 {
                    wts_locked = Some(false);
                }
            }
            WTSFreeMemory(buf as *mut core::ffi::c_void);
        }
    }

    if wts_locked == Some(true) {
        return SessionLockState::Locked {
            reason: "Windows WTS 会话标志显示当前处于锁屏状态 (WTS_SESSIONSTATE_LOCK)".to_string(),
        };
    }

    const DESKTOP_READOBJECTS: u32 = 0x0001;
    unsafe {
        let hdesk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if hdesk.is_null() {
            let err = GetLastError();
            if err == ERROR_ACCESS_DENIED {
                return SessionLockState::Locked {
                    reason:
                        "无法访问安全输入桌面 (ERROR_ACCESS_DENIED)，系统可能处于锁屏或 UAC 桌面"
                            .to_string(),
                };
            }
            return SessionLockState::Unknown {
                reason: format!("OpenInputDesktop 失败 (Win32 错误码 {err})"),
            };
        }

        let mut name_buf = [0u16; 256];
        let mut needed: u32 = 0;
        let ok = GetUserObjectInformationW(
            hdesk as _,
            UOI_NAME,
            name_buf.as_mut_ptr() as *mut core::ffi::c_void,
            (name_buf.len() * 2) as u32,
            &mut needed,
        );
        CloseDesktop(hdesk);

        if ok == 0 {
            return SessionLockState::Unknown {
                reason: format!(
                    "GetUserObjectInformationW(UOI_NAME) 失败 (Win32 错误码 {})",
                    GetLastError()
                ),
            };
        }

        let len = name_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(name_buf.len());
        let desk_name = String::from_utf16_lossy(&name_buf[..len]);
        if desk_name.eq_ignore_ascii_case("Winlogon")
            || desk_name.eq_ignore_ascii_case("Screen-saver")
        {
            return SessionLockState::Locked {
                reason: format!("当前活动输入桌面为安全桌面 `{desk_name}`，等待用户解锁"),
            };
        }
        if desk_name.eq_ignore_ascii_case("Default") {
            return SessionLockState::Unlocked {
                desktop_name: desk_name,
            };
        }
        SessionLockState::Locked {
            reason: format!("当前输入桌面非交互 Default 桌面 (`{desk_name}`)"),
        }
    }
}

#[cfg(not(windows))]
pub fn check_session_unlocked_windows() -> SessionLockState {
    SessionLockState::Unlocked {
        desktop_name: "Default".to_string(),
    }
}

#[cfg(windows)]
fn read_clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                return None;
            }
            let ptr = GlobalLock(handle as _) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < 1_048_576 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let s = String::from_utf16_lossy(slice);
            GlobalUnlock(handle as _);
            Some(s)
        })();
        CloseClipboard();
        result
    }
}

#[cfg(windows)]
fn write_clipboard_text(text: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };
    const CF_UNICODETEXT: u32 = 13;

    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err(format!(
                "OpenClipboard 失败 (Win32 错误码 {})",
                GetLastError()
            ));
        }
        let res = (|| {
            if EmptyClipboard() == 0 {
                return Err(format!(
                    "EmptyClipboard 失败 (Win32 错误码 {})",
                    GetLastError()
                ));
            }
            let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            if hmem.is_null() {
                return Err("GlobalAlloc 分配剪贴板内存失败".to_string());
            }
            let ptr = GlobalLock(hmem) as *mut u16;
            if ptr.is_null() {
                return Err("GlobalLock 失败".to_string());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            GlobalUnlock(hmem);
            if SetClipboardData(CF_UNICODETEXT, hmem as _).is_null() {
                return Err(format!(
                    "SetClipboardData 失败 (Win32 错误码 {})",
                    GetLastError()
                ));
            }
            Ok(())
        })();
        CloseClipboard();
        res
    }
}

/// 仅用于已通过 UIA 聚焦确认的输入框：备份剪贴板 -> 检查前台焦点 -> 写入目标文本 -> 发送单次 Ctrl+V -> 仅当内容未变时恢复原剪贴板。
#[cfg(windows)]
pub fn guarded_clipboard_paste(expected_hwnd: isize, text: &str) -> Result<(), String> {
    if !is_foreground_window(expected_hwnd) {
        return Err("粘贴前检测到前台窗口焦点已变化，立即中止输入以防干扰用户".to_string());
    }
    let backup = read_clipboard_text();
    write_clipboard_text(text)?;
    std::thread::sleep(std::time::Duration::from_millis(80));
    if !is_foreground_window(expected_hwnd) {
        if let Some(orig) = backup {
            if read_clipboard_text().as_deref() == Some(text) {
                let _ = write_clipboard_text(&orig);
            }
        }
        return Err("发送 Ctrl+V 前焦点已漂移，已恢复剪贴板并中止输入".to_string());
    }
    send_ctrl_v()?;
    std::thread::sleep(std::time::Duration::from_millis(200));

    if let Some(orig) = backup {
        if read_clipboard_text().as_deref() == Some(text) {
            let _ = write_clipboard_text(&orig);
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn guarded_clipboard_paste(_expected_hwnd: isize, _text: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn send_ctrl_v() -> Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_CONTROL,
    };
    const VK_V: u16 = 0x56;

    let make = |vk: u16, flags: u32| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };

    let inputs = [
        make(VK_CONTROL, 0),
        make(VK_V, 0),
        make(VK_V, KEYEVENTF_KEYUP),
        make(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err(format!(
            "SendInput(Ctrl+V) 未完整发送 ({sent}/{})",
            inputs.len()
        ));
    }
    Ok(())
}

/// 向已聚焦且前台窗口未漂移的 UIA 输入框发送单次 Enter（严禁重复发送）。
#[cfg(windows)]
pub fn send_single_enter(expected_hwnd: isize) -> Result<(), String> {
    if !is_foreground_window(expected_hwnd) {
        return Err("发送 Enter 前检测到前台窗口焦点已变化，已立即中止发送".to_string());
    }
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_RETURN,
    };

    let make = |flags: u32| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_RETURN,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [make(0), make(KEYEVENTF_KEYUP)];
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err(format!("SendInput(Enter) 未完整发送 ({sent}/2)"));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn send_single_enter(_expected_hwnd: isize) -> Result<(), String> {
    Ok(())
}
