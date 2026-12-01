//! 交互用户会话锁屏检测与受保护剪贴板/单次 Enter 辅助模块。
//!
//! 严格安全限制：
//! - 绝不尝试绕过 Windows 锁屏；
//! - 绝不自动输入 Windows PIN / 密码；
//! - 不因为显示器亮起就认为桌面已解锁，必须同时验证 WTS 会话锁状态与当前输入桌面名称；
//! - 剪贴板粘贴前必先备份原文本，且仅在粘贴后剪贴板仍等于本程序写入文本时才恢复。

use crate::uia::types::SessionLockState;

/// 检测当前 Windows 交互会话是否处于解锁状态。
#[cfg(windows)]
pub fn check_session_unlocked_windows() -> SessionLockState {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED};
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION,
    };
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
    };

    // 1. 通过 WTSQuerySessionInformationW(WTSSessionInfoEx) 查询官方锁屏标志（Win8/10/11：0=LOCKED, 1=UNLOCKED）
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
                // Win8+ / Win11 语义：0 = WTS_SESSIONSTATE_LOCK，1 = WTS_SESSIONSTATE_UNLOCK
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

    // 2. 通过 OpenInputDesktop + GetUserObjectInformationW(UOI_NAME) 验证当前活动输入桌面名称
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
        let _ = CloseHandle; // 保留导入兼容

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

/// 读取当前剪贴板中的 UTF-16 文本（若有）。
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

/// 向系统剪贴板写入 UTF-16 文本。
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

/// 仅用于已通过 UIA 聚焦确认的输入框：备份剪贴板 -> 写入目标文本 -> 发送单次 Ctrl+V -> 仅当剪贴板未被外部改写时恢复原内容。
#[cfg(windows)]
pub fn guarded_clipboard_paste(text: &str) -> Result<(), String> {
    let backup = read_clipboard_text();
    write_clipboard_text(text)?;
    std::thread::sleep(std::time::Duration::from_millis(60));
    send_ctrl_v()?;
    std::thread::sleep(std::time::Duration::from_millis(180));

    // 安全恢复条件：仅当剪贴板当前内容仍完全等于本程序刚写入的内容时才恢复备份
    if let Some(orig) = backup {
        if read_clipboard_text().as_deref() == Some(text) {
            let _ = write_clipboard_text(&orig);
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn guarded_clipboard_paste(_text: &str) -> Result<(), String> {
    Ok(())
}

/// 向已聚焦的 UIA 输入框发送单次 Ctrl+V。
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

/// 向已聚焦的 UIA 输入框发送单次 Enter（严禁重复发送）。
#[cfg(windows)]
pub fn send_single_enter() -> Result<(), String> {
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
pub fn send_single_enter() -> Result<(), String> {
    Ok(())
}
