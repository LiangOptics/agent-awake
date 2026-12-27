//! 统一 UI 层入口：保留原 Win32 系统托盘与平台通知，并在新/旧主窗口间支持无缝切换与一键回退。

pub mod dialogs;
#[cfg(feature = "modern-ui")]
pub mod gdiplus;
#[cfg(feature = "legacy-ui")]
pub mod legacy_window;
#[cfg(feature = "modern-ui")]
pub mod modern_window;
pub mod theme;

use crate::app_state::{format_tooltip, SnapshotProvider};
use crate::commands::*;
use crate::models::{QuotaWaitMode, StatusSnapshot, TrayColor};
use crate::platform_win::{
    add_tray_icon, enable_dpi_awareness, remove_tray_icon, send_tray_toast, show_tray_context_menu,
    update_tray_icon, wide, TrayIconSet, WM_TRAY_CALLBACK,
};
use crate::ui::theme::ThemeKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetWindowLongPtrW, KillTimer,
    LoadCursorW, MsgWaitForMultipleObjects, PeekMessageW, PostQuitMessage, RegisterClassW,
    SetTimer, SetWindowLongPtrW, TranslateMessage, GWLP_USERDATA, IDC_ARROW, MSG, PM_REMOVE,
    QS_ALLINPUT, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_POWERBROADCAST,
    WM_QUIT, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
};

const TIMER_REFRESH_ID: usize = 1;
const TIMER_QUICK_REFRESH_ID: usize = 2;

/// 主窗口 UI 实现模式（默认 Modern，可通过 `--legacy-ui` 或 `--no-default-features --features legacy-ui` 随时回退）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UiMode {
    #[default]
    Modern,
    Legacy,
}

/// UI 启动参数（仅影响外观与展示，不触碰核心业务规则）。
#[derive(Clone, Copy, Debug)]
pub struct UiLaunchOptions {
    pub start_minimized: bool,
    pub mode: UiMode,
    pub initial_theme: ThemeKind,
}

impl Default for UiLaunchOptions {
    fn default() -> Self {
        Self {
            start_minimized: false,
            mode: UiMode::default(),
            initial_theme: ThemeKind::Dark,
        }
    }
}

enum MainWindow {
    #[cfg(feature = "modern-ui")]
    Modern(modern_window::ModernStatusWindow),
    #[cfg(feature = "legacy-ui")]
    Legacy(legacy_window::LegacyStatusWindow),
}

impl MainWindow {
    #[allow(unused_variables)]
    unsafe fn create(
        mode: UiMode,
        initial_theme: ThemeKind,
        hinstance: HINSTANCE,
        tray_hwnd: HWND,
        icons: &TrayIconSet,
        initial: &StatusSnapshot,
    ) -> Self {
        match mode {
            #[cfg(feature = "modern-ui")]
            UiMode::Modern => Self::Modern(modern_window::ModernStatusWindow::create(
                hinstance,
                tray_hwnd,
                icons,
                initial,
                initial_theme,
            )),
            #[cfg(feature = "legacy-ui")]
            UiMode::Legacy => Self::Legacy(legacy_window::LegacyStatusWindow::create(
                hinstance, tray_hwnd, icons, initial,
            )),
            #[cfg(all(not(feature = "modern-ui"), feature = "legacy-ui"))]
            UiMode::Modern => Self::Legacy(legacy_window::LegacyStatusWindow::create(
                hinstance, tray_hwnd, icons, initial,
            )),
            #[cfg(all(feature = "modern-ui", not(feature = "legacy-ui")))]
            UiMode::Legacy => Self::Modern(modern_window::ModernStatusWindow::create(
                hinstance,
                tray_hwnd,
                icons,
                initial,
                initial_theme,
            )),
        }
    }

    unsafe fn show_and_focus(&self) {
        match self {
            #[cfg(feature = "modern-ui")]
            Self::Modern(w) => w.show_and_focus(),
            #[cfg(feature = "legacy-ui")]
            Self::Legacy(w) => w.show_and_focus(),
        }
    }

    unsafe fn update(&mut self, snap: &StatusSnapshot) {
        match self {
            #[cfg(feature = "modern-ui")]
            Self::Modern(w) => w.update(snap),
            #[cfg(feature = "legacy-ui")]
            Self::Legacy(w) => w.update(snap),
        }
    }

    unsafe fn hwnd(&self) -> HWND {
        match self {
            #[cfg(feature = "modern-ui")]
            Self::Modern(w) => w.hwnd(),
            #[cfg(feature = "legacy-ui")]
            Self::Legacy(w) => w.hwnd(),
        }
    }

    unsafe fn notify_logs_cleared(&mut self) {
        match self {
            #[cfg(feature = "modern-ui")]
            Self::Modern(w) => w.notify_logs_cleared(),
            #[cfg(feature = "legacy-ui")]
            Self::Legacy(_) => {}
        }
    }

    unsafe fn destroy(&mut self) {
        match self {
            #[cfg(feature = "modern-ui")]
            Self::Modern(w) => w.destroy(),
            #[cfg(feature = "legacy-ui")]
            Self::Legacy(w) => w.destroy(),
        }
    }
}

struct TrayHostState {
    action_tx: Sender<UiAction>,
    snapshot_fn: SnapshotProvider,
    toast_rx: Receiver<ToastMessage>,
    tray_hwnd: HWND,
    main_window: MainWindow,
    icons: TrayIconSet,
    current_color: TrayColor,
    last_tooltip: String,
}

/// 兼容旧签名入口（使用默认现代 UI）。
pub fn run_tray_loop(
    snapshot_fn: SnapshotProvider,
    action_tx: Sender<UiAction>,
    toast_rx: Receiver<ToastMessage>,
    shutdown_flag: Arc<AtomicBool>,
    start_minimized: bool,
) {
    run_tray_loop_with_options(
        snapshot_fn,
        action_tx,
        toast_rx,
        shutdown_flag,
        UiLaunchOptions {
            start_minimized,
            ..UiLaunchOptions::default()
        },
    );
}

/// 带 UI 模式与默认主题参数的托盘及主窗口事件循环。
pub fn run_tray_loop_with_options(
    snapshot_fn: SnapshotProvider,
    action_tx: Sender<UiAction>,
    toast_rx: Receiver<ToastMessage>,
    shutdown_flag: Arc<AtomicBool>,
    options: UiLaunchOptions,
) {
    enable_dpi_awareness();
    #[cfg(feature = "modern-ui")]
    let _gdiplus = gdiplus::GdiPlusRuntime::start();

    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let icons = TrayIconSet::create();

        let tray_class = wide("AgentAwakeTrayClass");
        let wc_tray = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(tray_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icons.app_big,
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: tray_class.as_ptr(),
        };
        RegisterClassW(&wc_tray);

        let tray_title = wide("Agent Awake Tray");
        let tray_hwnd = CreateWindowExW(
            0,
            tray_class.as_ptr(),
            tray_title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );

        let initial = snapshot_fn();
        let initial_tip = format_tooltip(&initial);
        let main_window = MainWindow::create(
            options.mode,
            options.initial_theme,
            hinstance,
            tray_hwnd,
            &icons,
            &initial,
        );

        let state = Box::new(TrayHostState {
            action_tx,
            snapshot_fn,
            toast_rx,
            tray_hwnd,
            main_window,
            icons,
            current_color: initial.tray_color,
            last_tooltip: initial_tip.clone(),
        });
        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(tray_hwnd, GWLP_USERDATA, state_ptr as isize);

        add_tray_icon(
            tray_hwnd,
            (*state_ptr).icons.get(initial.tray_color),
            &initial_tip,
        );

        if !options.start_minimized {
            (*state_ptr).main_window.show_and_focus();
        }

        SetTimer(tray_hwnd, TIMER_REFRESH_ID, 1000, None);

        let mut msg: MSG = std::mem::zeroed();
        loop {
            if shutdown_flag.load(Ordering::SeqCst) {
                break;
            }
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    break;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if msg.message == WM_QUIT || shutdown_flag.load(Ordering::SeqCst) {
                break;
            }
            MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 250, QS_ALLINPUT);
        }

        KillTimer(tray_hwnd, TIMER_REFRESH_ID);
        KillTimer(tray_hwnd, TIMER_QUICK_REFRESH_ID);
        remove_tray_icon(tray_hwnd);
        (*state_ptr).main_window.destroy();
        SetWindowLongPtrW(tray_hwnd, GWLP_USERDATA, 0);
        DestroyWindow(tray_hwnd);
        let _ = Box::from_raw(state_ptr);
    }
}

unsafe fn refresh_ui(state: &mut TrayHostState) {
    let snap = (state.snapshot_fn)();
    let tip = format_tooltip(&snap);
    if snap.tray_color != state.current_color || tip != state.last_tooltip {
        update_tray_icon(state.tray_hwnd, state.icons.get(snap.tray_color), &tip);
        state.current_color = snap.tray_color;
        state.last_tooltip = tip;
    }

    state.main_window.update(&snap);

    while let Ok(toast) = state.toast_rx.try_recv() {
        send_tray_toast(state.tray_hwnd, &toast);
    }
}

unsafe fn handle_command(state: &mut TrayHostState, cmd: usize) {
    match cmd {
        CMD_OPEN_STATUS => {
            refresh_ui(state);
            state.main_window.show_and_focus();
            return;
        }
        CMD_HOLD_CUSTOM => {
            let snap = (state.snapshot_fn)();
            if snap.manual_hold_until.is_some() {
                let _ = state.action_tx.send(UiAction::SetManualHold(None));
            } else {
                let parent = state.main_window.hwnd();
                if let Some(hours) = dialogs::show_temp_hold_hours_dialog(parent) {
                    let _ = state.action_tx.send(UiAction::SetTempHoldHours(hours));
                } else {
                    return;
                }
            }
        }
        CMD_HOLD_CANCEL => {
            let _ = state.action_tx.send(UiAction::SetManualHold(None));
        }
        CMD_TOGGLE_PAUSE => {
            let _ = state.action_tx.send(UiAction::TogglePauseGuard);
        }
        CMD_TOGGLE_AUTO_RESUME => {
            let _ = state.action_tx.send(UiAction::ToggleAutoResume);
        }
        CMD_CANCEL_PENDING => {
            let _ = state.action_tx.send(UiAction::CancelPendingResumes);
        }
        CMD_CREATE_RESUME => {
            let parent = state.main_window.hwnd();
            if let Some(draft) = dialogs::show_create_resume_task_dialog(parent) {
                let _ = state.action_tx.send(UiAction::CreateManualResume(draft));
            } else {
                return;
            }
        }
        CMD_MANAGE_PENDING => {
            let snap = (state.snapshot_fn)();
            let tasks: Vec<crate::models::PendingResume> =
                crate::app_state::active_pending_resumes(&snap)
                    .into_iter()
                    .cloned()
                    .collect();
            let parent = state.main_window.hwnd();
            if let Some(act) = dialogs::show_pending_tasks_manager_dialog(parent, tasks) {
                match act {
                    dialogs::PendingTaskDialogAction::Locate(id) => {
                        let _ = state.action_tx.send(UiAction::LocateTargetSession(id));
                    }
                    dialogs::PendingTaskDialogAction::BindCurrent(id) => {
                        let _ = state.action_tx.send(UiAction::BindCurrentSession(id));
                    }
                    dialogs::PendingTaskDialogAction::Retry(id) => {
                        let _ = state.action_tx.send(UiAction::RetrySingleResume(id));
                    }
                    dialogs::PendingTaskDialogAction::CancelOne(id) => {
                        let _ = state.action_tx.send(UiAction::CancelSingleResume(id));
                    }
                }
            } else {
                return;
            }
        }
        CMD_RETRY_NOW => {
            let _ = state.action_tx.send(UiAction::RetryResumeNow);
        }
        CMD_MODE_ENERGY => {
            let _ = state
                .action_tx
                .send(UiAction::SetQuotaWaitMode(QuotaWaitMode::EnergySaving));
        }
        CMD_MODE_RELIABLE => {
            let _ = state
                .action_tx
                .send(UiAction::SetQuotaWaitMode(QuotaWaitMode::ReliableResume));
        }
        CMD_TOGGLE_MODE_AB => {
            let snap = (state.snapshot_fn)();
            let next = if snap.quota_wait_mode == QuotaWaitMode::EnergySaving {
                QuotaWaitMode::ReliableResume
            } else {
                QuotaWaitMode::EnergySaving
            };
            let _ = state.action_tx.send(UiAction::SetQuotaWaitMode(next));
        }
        CMD_TOGGLE_AUTOSTART => {
            let _ = state.action_tx.send(UiAction::ToggleAutostart);
        }
        CMD_OPEN_LOG => {
            let _ = state.action_tx.send(UiAction::OpenLogFile);
            open_log_file_in_notepad();
        }
        CMD_CLEAR_LOGS => {
            let parent = state.main_window.hwnd();
            if dialogs::show_clear_logs_confirm_dialog(parent) {
                let _ = state.action_tx.send(UiAction::ClearLogs);
                state.main_window.notify_logs_cleared();
            } else {
                return;
            }
        }
        CMD_EXIT => {
            let _ = state.action_tx.send(UiAction::Exit);
            PostQuitMessage(0);
            return;
        }
        _ => return,
    }
    // 立即安排 50ms 快速刷新（同时 1000ms 主定时器兜底），确保主界面、右上角与托盘状态即时同步
    SetTimer(state.tray_hwnd, TIMER_QUICK_REFRESH_ID, 50, None);
    refresh_ui(state);
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayHostState;
    if !ptr.is_null() {
        let state = &mut *ptr;
        match msg {
            WM_TIMER if wparam == TIMER_REFRESH_ID => {
                refresh_ui(state);
                return 0;
            }
            WM_TIMER if wparam == TIMER_QUICK_REFRESH_ID => {
                KillTimer(hwnd, TIMER_QUICK_REFRESH_ID);
                refresh_ui(state);
                return 0;
            }
            WM_TRAY_CALLBACK => {
                let ev = (lparam & 0xFFFF) as u32;
                if ev == WM_RBUTTONUP {
                    let snap = (state.snapshot_fn)();
                    show_tray_context_menu(state.tray_hwnd, &snap);
                } else if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                    refresh_ui(state);
                    state.main_window.show_and_focus();
                }
                return 0;
            }
            WM_COMMAND => {
                let cmd = wparam & 0xFFFF;
                handle_command(state, cmd);
                return 0;
            }
            WM_POWERBROADCAST => {
                let _ = state.action_tx.send(UiAction::PowerResumed);
                return 1;
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return 0;
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
