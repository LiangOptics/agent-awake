//! 统一 Windows 电源防睡眠管理与系统睡眠/唤醒通知监听。
//! - 防睡眠请求复用自 Barista (`rust/barista/src/power.rs`, Copyright (c) 2026 Connor Bescos, MIT License)
//! - 系统挂起/唤醒回调复用自 Agent Power Guard (`src/probes.rs`, Copyright (c) 2026 Agent Power Guard, MIT License)
//!
//! 设计保证：
//! - 仅申请 `PowerRequestSystemRequired`，绝不申请 `PowerRequestDisplayRequired`（不阻止显示器关闭与锁屏）。
//! - 不修改 Windows 电源计划，不主动触发睡眠，不模拟键鼠，不人为制造负载。
//! - 请求对象归属当前进程句柄，程序正常退出或崩溃后由内核自动释放。
//! - 申请与释放严格幂等，支持可注入 `FakePower` 便于单元测试与无副作用隔离测试。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// 电源防睡眠后端抽象接口。
/// 严格分离系统防睡眠 (`PowerRequestSystemRequired`) 与 UIA 唤醒期间的临时亮屏 (`PowerRequestDisplayRequired`)：
/// - 正常防睡眠/保持唤醒/临时保持均仅申请 `PowerRequestSystemRequired`，允许显示器正常关闭与锁屏；
/// - 仅在执行 Windows UIA 自动续跑唤醒屏幕的短窗口内临时申请 `PowerRequestDisplayRequired`；
/// - 释放临时亮屏请求时绝不撤销正在生效的系统防睡眠请求。
pub trait PowerAsserting: Send {
    /// 幂等激活系统防睡眠（不阻止显示器关闭）。
    fn activate(&mut self, reason: &str) -> Result<(), String>;
    /// 幂等释放系统防睡眠，恢复 Windows 原有睡眠策略。
    fn deactivate(&mut self);
    /// 当前是否持有系统防睡眠请求。
    fn is_active(&self) -> bool;

    /// 临时申请显示器保持开启（仅用于 UIA 唤醒桌面操作，不绕过锁屏，操作完毕立即释放）。
    fn activate_display_temp(&mut self, reason: &str) -> Result<(), String> {
        let _ = reason;
        Ok(())
    }
    /// 释放临时显示器开启请求（绝不影响系统防睡眠请求）。
    fn deactivate_display_temp(&mut self) {}
    /// 当前是否持有临时显示器开启请求。
    fn is_display_active(&self) -> bool {
        false
    }
}

/// 返回当前平台的真实电源管理实现。
pub fn native() -> Box<dyn PowerAsserting> {
    #[cfg(windows)]
    return Box::new(windows::WindowsPower::default());
    #[cfg(not(windows))]
    return Box::new(FakePower::default());
}

/// 用于自动化测试与 `--serve` 隔离模式的内存电源桩（不触碰操作系统电源状态）。
#[derive(Clone, Default)]
pub struct FakePower {
    inner: Arc<Mutex<FakePowerInner>>,
}

#[derive(Default)]
struct FakePowerInner {
    active: bool,
    reason: Option<String>,
    activate_count: u64,
    deactivate_count: u64,
    display_active: bool,
    display_reason: Option<String>,
    display_activate_count: u64,
    display_deactivate_count: u64,
    fail_next: bool,
    fail_error: Option<String>,
}

impl FakePower {
    pub fn active(&self) -> bool {
        self.inner.lock().unwrap().active
    }

    pub fn display_active(&self) -> bool {
        self.inner.lock().unwrap().display_active
    }

    pub fn reason(&self) -> Option<String> {
        self.inner.lock().unwrap().reason.clone()
    }

    pub fn activate_count(&self) -> u64 {
        self.inner.lock().unwrap().activate_count
    }

    pub fn deactivate_count(&self) -> u64 {
        self.inner.lock().unwrap().deactivate_count
    }

    pub fn display_activate_count(&self) -> u64 {
        self.inner.lock().unwrap().display_activate_count
    }

    pub fn display_deactivate_count(&self) -> u64 {
        self.inner.lock().unwrap().display_deactivate_count
    }

    pub fn set_fail(&self, fail: bool) {
        let mut g = self.inner.lock().unwrap();
        g.fail_next = fail;
        if !fail {
            g.fail_error = None;
        }
    }

    pub fn set_fail_with_error(&self, err: impl Into<String>) {
        let mut g = self.inner.lock().unwrap();
        g.fail_next = true;
        g.fail_error = Some(err.into());
    }
}

impl PowerAsserting for FakePower {
    fn activate(&mut self, reason: &str) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        if g.fail_next {
            return Err(g.fail_error.clone().unwrap_or_else(|| {
                "PowerSetRequest(SystemRequired) 失败 (Win32 错误码 5)".to_string()
            }));
        }
        if g.active && g.reason.as_deref() == Some(reason) {
            return Ok(());
        }
        g.active = true;
        g.reason = Some(reason.to_string());
        g.activate_count += 1;
        Ok(())
    }

    fn deactivate(&mut self) {
        let mut g = self.inner.lock().unwrap();
        if g.active {
            g.active = false;
            g.reason = None;
            g.deactivate_count += 1;
        }
    }

    fn is_active(&self) -> bool {
        self.inner.lock().unwrap().active
    }

    fn activate_display_temp(&mut self, reason: &str) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        if g.fail_next {
            return Err(g.fail_error.clone().unwrap_or_else(|| {
                "PowerSetRequest(DisplayRequired) 失败 (Win32 错误码 5)".to_string()
            }));
        }
        if g.display_active && g.display_reason.as_deref() == Some(reason) {
            return Ok(());
        }
        g.display_active = true;
        g.display_reason = Some(reason.to_string());
        g.display_activate_count += 1;
        Ok(())
    }

    fn deactivate_display_temp(&mut self) {
        let mut g = self.inner.lock().unwrap();
        if g.display_active {
            g.display_active = false;
            g.display_reason = None;
            g.display_deactivate_count += 1;
        }
    }

    fn is_display_active(&self) -> bool {
        self.inner.lock().unwrap().display_active
    }
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Power::{
        PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired,
        PowerRequestSystemRequired, PowerSetRequest, POWER_REQUEST_TYPE,
    };
    use windows_sys::Win32::System::Threading::{
        POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
    };

    /// Windows 电源请求对象（不绑定特定线程，系统防睡眠与临时亮屏使用独立句柄互不干扰）。
    struct PowerHandle {
        handle: HANDLE,
        request_type: POWER_REQUEST_TYPE,
        set: bool,
        reason: String,
    }

    // SAFETY: Windows PowerCreateRequest 返回的内核句柄可在任意线程安全清除与关闭。
    unsafe impl Send for PowerHandle {}

    impl Drop for PowerHandle {
        fn drop(&mut self) {
            unsafe {
                if self.set {
                    PowerClearRequest(self.handle, self.request_type);
                }
                CloseHandle(self.handle);
            }
        }
    }

    fn create_and_set(
        request_type: POWER_REQUEST_TYPE,
        type_label: &str,
        reason: &str,
    ) -> Result<PowerHandle, String> {
        let safe_reason = if reason.trim().is_empty() {
            "Agent Awake: AI Agent task running"
        } else {
            reason.trim()
        };
        let mut wide: Vec<u16> = safe_reason.encode_utf16().chain([0]).collect();
        let context = REASON_CONTEXT {
            Version: 0, // POWER_REQUEST_CONTEXT_VERSION
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: wide.as_mut_ptr(),
            },
        };
        let handle = unsafe { PowerCreateRequest(&context) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            let code = unsafe { GetLastError() };
            let io_err = std::io::Error::from_raw_os_error(code as i32);
            return Err(format!(
                "PowerCreateRequest({type_label}) 失败 (Win32 错误码 {code}): {io_err}"
            ));
        }
        let mut next = PowerHandle {
            handle,
            request_type,
            set: false,
            reason: safe_reason.to_string(),
        };
        if unsafe { PowerSetRequest(handle, request_type) } == 0 {
            let code = unsafe { GetLastError() };
            let io_err = std::io::Error::from_raw_os_error(code as i32);
            return Err(format!(
                "PowerSetRequest({type_label}) 失败 (Win32 错误码 {code}): {io_err}"
            ));
        }
        next.set = true;
        Ok(next)
    }

    #[derive(Default)]
    pub struct WindowsPower {
        system_handle: Option<PowerHandle>,
        display_handle: Option<PowerHandle>,
    }

    impl super::PowerAsserting for WindowsPower {
        fn activate(&mut self, reason: &str) -> Result<(), String> {
            // 严格幂等：相同原因且已激活时不重复创建句柄。
            if let Some(cur) = &self.system_handle {
                if cur.set && cur.reason == reason {
                    return Ok(());
                }
            }
            let next = create_and_set(PowerRequestSystemRequired, "SystemRequired", reason)?;
            // 先确保新请求生效，再替换并自动释放旧请求，避免窗口期漏保护。
            self.system_handle = Some(next);
            Ok(())
        }

        fn deactivate(&mut self) {
            self.system_handle = None;
        }

        fn is_active(&self) -> bool {
            self.system_handle.as_ref().is_some_and(|h| h.set)
        }

        fn activate_display_temp(&mut self, reason: &str) -> Result<(), String> {
            if let Some(cur) = &self.display_handle {
                if cur.set && cur.reason == reason {
                    return Ok(());
                }
            }
            let next = create_and_set(PowerRequestDisplayRequired, "DisplayRequired", reason)?;
            self.display_handle = Some(next);
            Ok(())
        }

        fn deactivate_display_temp(&mut self) {
            self.display_handle = None;
        }

        fn is_display_active(&self) -> bool {
            self.display_handle.as_ref().is_some_and(|h| h.set)
        }
    }
}

/// 监听 Windows 挂起/自动唤醒事件（`PowerRegisterSuspendResumeNotification`）。
/// 用于在 S3 定时唤醒后立即触发额度复核与续跑调度。
pub struct WakeEventTracker {
    last_auto_resume_epoch: AtomicU64,
    last_user_resume_epoch: AtomicU64,
    last_suspend_epoch: AtomicU64,
    wake_seq: AtomicU64,
    registered: AtomicBool,
}

impl WakeEventTracker {
    pub fn start() -> Arc<Self> {
        let tracker = Arc::new(Self {
            last_auto_resume_epoch: AtomicU64::new(0),
            last_user_resume_epoch: AtomicU64::new(0),
            last_suspend_epoch: AtomicU64::new(0),
            wake_seq: AtomicU64::new(0),
            registered: AtomicBool::new(false),
        });

        #[cfg(windows)]
        {
            let weak = Arc::downgrade(&tracker);
            let boxed = Box::into_raw(Box::new(weak));
            unsafe {
                use windows_sys::Win32::Foundation::HANDLE;
                use windows_sys::Win32::System::Power::{
                    PowerRegisterSuspendResumeNotification, DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS,
                };
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
                    PBT_APMSUSPEND,
                };

                unsafe extern "system" fn power_cb(
                    context: *const core::ffi::c_void,
                    event_type: u32,
                    _setting: *const core::ffi::c_void,
                ) -> u32 {
                    if !context.is_null() {
                        let weak_ref = &*(context as *const std::sync::Weak<WakeEventTracker>);
                        if let Some(arc) = weak_ref.upgrade() {
                            let ts = crate::models::now() as u64;
                            if event_type == PBT_APMSUSPEND {
                                arc.last_suspend_epoch.store(ts, Ordering::Relaxed);
                            } else if event_type == PBT_APMRESUMEAUTOMATIC {
                                arc.last_auto_resume_epoch.store(ts, Ordering::Relaxed);
                                arc.wake_seq.fetch_add(1, Ordering::Release);
                            } else if event_type == PBT_APMRESUMESUSPEND {
                                arc.last_user_resume_epoch.store(ts, Ordering::Relaxed);
                                arc.wake_seq.fetch_add(1, Ordering::Release);
                            }
                        }
                    }
                    0
                }

                let params = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
                    Callback: Some(power_cb),
                    Context: boxed as *mut core::ffi::c_void,
                };
                let mut reg_handle: *mut core::ffi::c_void = std::ptr::null_mut();
                let res = PowerRegisterSuspendResumeNotification(
                    DEVICE_NOTIFY_CALLBACK,
                    &params as *const _ as HANDLE,
                    &mut reg_handle,
                );
                if res == 0 {
                    tracker.registered.store(true, Ordering::Relaxed);
                } else {
                    drop(Box::from_raw(boxed));
                }
            }
        }

        tracker
    }

    pub fn is_registered(&self) -> bool {
        self.registered.load(Ordering::Relaxed)
    }

    pub fn wake_seq(&self) -> u64 {
        self.wake_seq.load(Ordering::Acquire)
    }

    pub fn last_wake_label(&self) -> Option<String> {
        let auto_ts = self.last_auto_resume_epoch.load(Ordering::Relaxed);
        let user_ts = self.last_user_resume_epoch.load(Ordering::Relaxed);
        match (auto_ts, user_ts) {
            (0, 0) => None,
            (a, u) if u >= a => Some(format!(
                "用户交互唤醒 ({})",
                crate::models::format_local_time(u as f64)
            )),
            (a, _) => Some(format!(
                "定时/自动唤醒 ({})",
                crate::models::format_local_time(a as f64)
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_power_is_idempotent() {
        let mut p = FakePower::default();
        assert!(!p.is_active());
        p.activate("Codex running").unwrap();
        p.activate("Codex running").unwrap();
        assert_eq!(p.activate_count(), 1);
        assert!(p.is_active());
        p.deactivate();
        p.deactivate();
        assert_eq!(p.deactivate_count(), 1);
        assert!(!p.is_active());
    }
}
