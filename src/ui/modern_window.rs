//! 第二代 Windows 11 Fluent 风格纯 Rust 原生状态窗口。
//! 视觉层级：
//! 1. 顶部品牌栏（图标 + 标题 + 主题切换）
//! 2. Hero Card（随系统状态动态切换渐变：星云蓝紫 / 极光青绿 / 琥珀橙粉）
//! 3. 双 Agent 品牌色差异化玻璃卡片（Codex 青绿系 | Antigravity 蓝紫粉系）
//! 4. 额度恢复与自动续跑玻璃卡片
//! 5. 主次分明快捷操作区（唯一渐变主按钮 + 浅彩高频次按钮 + Toggle Switch + 低强调描边按钮）
//! 6. 最近事件与诊断卡片（五色语义日志胶囊）+ 底部状态栏
//!
//! 严守零业务侵入：只读取 `StatusSnapshot`，所有交互原样转发既有命令 ID。

use crate::app_state::{
    active_pending_resumes, format_temp_hold_remaining, has_retryable_resume, overall_status_badge,
    render_fingerprint, short_hm, short_time, EventLevel, UiEventTracker,
};
use crate::commands::*;
use crate::models::{
    format_local_time, AgentKind, EffectivePowerState, QuotaWaitMode, ResumeStatus, StatusSnapshot,
    TrayColor,
};
use crate::platform_win::{
    apply_dwm_window_style, autostart, get_window_dpi, wide, TrayIconSet, APP_ICON_64_RGBA,
};
use crate::ui::gdiplus::{CachedBitmap, Canvas, RectF, TextAlign, VectorIcon};
use crate::ui::theme::{
    AgentCardTokens, AgentCardVisualState, Color, HeroTheme, HeroVisualState, Palette, ThemeKind,
};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EndPaint, InvalidateRect, SelectObject, HBITMAP, PAINTSTRUCT, SRCCOPY,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW, IsIconic,
    IsWindowVisible, KillTimer, LoadCursorW, MessageBoxW, RegisterClassW, SendMessageW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, CW_USEDEFAULT, GWLP_USERDATA, HTCLIENT, ICON_BIG, ICON_SMALL, IDC_ARROW,
    IDC_HAND, IDYES, MB_ICONQUESTION, MB_YESNO, MINMAXINFO, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE,
    SW_RESTORE, SW_SHOW, WM_CLOSE, WM_COMMAND, WM_DPICHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_SIZE,
    WM_TIMER, WNDCLASSW, WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
    WS_THICKFRAME,
};

const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_PULSE_ID: usize = 3;
const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonKind {
    ToggleTheme,
    TogglePause,
    ManualHold,
    ToggleAutoResume,
    RetryNow,
    ToggleWaitMode,
    OpenLog,
    ClearLogs,
    CreateResume,
    ManagePending,
    CancelPending,
}

#[derive(Clone, Debug)]
struct HitButton {
    kind: ButtonKind,
    rect: RectF,
    enabled: bool,
}

struct ModernCtx {
    tray_hwnd: HWND,
    theme: ThemeKind,
    dpi: u32,
    snapshot: StatusSnapshot,
    fingerprint: String,
    tracker: UiEventTracker,
    logo: Option<CachedBitmap>,
    buttons: Vec<HitButton>,
    hovered: Option<ButtonKind>,
    pressed: Option<ButtonKind>,
    tracking_mouse: bool,
    feedback_text: Option<(String, EventLevel)>,
    animations_allowed: bool,
    pulse_running: bool,
    pulse_step: u32,
    bg_cache_bmp: HBITMAP,
    bg_cache_key: (i32, i32, ThemeKind),
}

impl Drop for ModernCtx {
    fn drop(&mut self) {
        if !self.bg_cache_bmp.is_null() {
            unsafe {
                DeleteObject(self.bg_cache_bmp as _);
            }
            self.bg_cache_bmp = std::ptr::null_mut();
        }
    }
}

impl ModernCtx {
    fn scale(&self) -> f32 {
        (self.dpi as f32 / 96.0).clamp(1.0, 2.5)
    }

    fn pulse_value(&self) -> f32 {
        if !self.animations_allowed || !self.pulse_running {
            return 0.55;
        }
        let rad = (self.pulse_step as f32) * 0.55;
        rad.sin() * 0.5 + 0.5
    }

    fn needs_pulse(&self) -> bool {
        if !self.animations_allowed {
            return false;
        }
        let s = &self.snapshot;
        s.preventing_sleep
            || s.codex.running
            || s.antigravity.running
            || s.tray_color == TrayColor::Yellow
    }

    unsafe fn sync_pulse_timer(&mut self, hwnd: HWND) {
        let should_run = IsWindowVisible(hwnd) != 0 && self.needs_pulse();
        if should_run && !self.pulse_running {
            // 舒缓低频 600ms 呼吸节拍（~1.6 Hz），配合离屏背景缓存使开窗 CPU < 1%，隐藏/空闲时立即停表归零
            SetTimer(hwnd, TIMER_PULSE_ID, 600, None);
            self.pulse_running = true;
        } else if !should_run && self.pulse_running {
            KillTimer(hwnd, TIMER_PULSE_ID);
            self.pulse_running = false;
        }
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<(ButtonKind, bool)> {
        for b in &self.buttons {
            if b.rect.contains(x, y) {
                return Some((b.kind, b.enabled));
            }
        }
        None
    }

    unsafe fn apply_dwm(&self, hwnd: HWND) {
        let pal = Palette::for_kind(self.theme);
        let caption_rgb = if self.theme == ThemeKind::Dark {
            (13, 19, 34)
        } else {
            (242, 247, 253)
        };
        apply_dwm_window_style(
            hwnd,
            self.theme == ThemeKind::Dark,
            caption_rgb,
            pal.text_primary.to_rgb_tuple(),
        );
    }

    fn set_feedback(&mut self, msg: impl Into<String>, level: EventLevel) {
        let m = msg.into();
        self.tracker
            .push_action_feedback(crate::models::now(), m.clone(), level);
        self.feedback_text = Some((m, level));
    }
}

fn system_animations_enabled() -> bool {
    let mut enabled: i32 = 1;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            &mut enabled as *mut i32 as *mut core::ffi::c_void,
            0,
        )
    };
    if ok != 0 {
        enabled != 0
    } else {
        true
    }
}

pub struct ModernStatusWindow {
    hwnd: HWND,
}

impl ModernStatusWindow {
    #[allow(clippy::missing_safety_doc)]
    pub unsafe fn create(
        hinstance: HINSTANCE,
        tray_hwnd: HWND,
        icons: &TrayIconSet,
        initial: &StatusSnapshot,
        initial_theme: ThemeKind,
    ) -> Self {
        let cls_name = wide("AgentAwakeModernStatusClass");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(modern_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icons.app_big,
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let title = wide("Agent Awake — 智能防睡眠与自动续跑");
        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED
                | WS_CAPTION
                | WS_SYSMENU
                | WS_MINIMIZEBOX
                | WS_MAXIMIZEBOX
                | WS_THICKFRAME,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            810,
            824,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );

        let dpi = get_window_dpi(hwnd);
        let scale = (dpi as f32 / 96.0).clamp(1.0, 2.5);
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            (812.0 * scale).round() as i32,
            (826.0 * scale).round() as i32,
            SWP_NOZORDER | SWP_NOACTIVATE | 0x0002,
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

        let mut tracker = UiEventTracker::new(6);
        tracker.observe(initial);
        let ctx = Box::new(ModernCtx {
            tray_hwnd,
            theme: initial_theme,
            dpi,
            fingerprint: render_fingerprint(initial),
            snapshot: initial.clone(),
            tracker,
            logo: CachedBitmap::from_rgba(64, 64, APP_ICON_64_RGBA),
            buttons: Vec::with_capacity(10),
            hovered: None,
            pressed: None,
            tracking_mouse: false,
            feedback_text: None,
            animations_allowed: system_animations_enabled(),
            pulse_running: false,
            pulse_step: 0,
            bg_cache_bmp: std::ptr::null_mut(),
            bg_cache_key: (0, 0, initial_theme),
        });
        ctx.apply_dwm(hwnd);

        let ctx_ptr = Box::into_raw(ctx);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);

        Self { hwnd }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    #[allow(clippy::missing_safety_doc)]
    pub unsafe fn notify_logs_cleared(&mut self) {
        let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut ModernCtx;
        if ptr.is_null() {
            return;
        }
        let ctx = &mut *ptr;
        ctx.tracker.clear_for_log_reset(crate::models::now());
        ctx.feedback_text = Some((
            "已清除历史日志（配置与任务状态已保留）".to_string(),
            EventLevel::Success,
        ));
        if IsWindowVisible(self.hwnd) != 0 {
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
        }
    }

    #[allow(clippy::missing_safety_doc)]
    pub unsafe fn show_and_focus(&self) {
        if IsIconic(self.hwnd) != 0 {
            ShowWindow(self.hwnd, SW_RESTORE);
        } else {
            ShowWindow(self.hwnd, SW_SHOW);
        }
        SetForegroundWindow(self.hwnd);
        let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut ModernCtx;
        if !ptr.is_null() {
            (*ptr).sync_pulse_timer(self.hwnd);
        }
        InvalidateRect(self.hwnd, std::ptr::null(), 0);
    }

    #[allow(clippy::missing_safety_doc)]
    pub unsafe fn update(&mut self, snap: &StatusSnapshot) {
        let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut ModernCtx;
        if ptr.is_null() {
            return;
        }
        let ctx = &mut *ptr;
        let fp = render_fingerprint(snap);
        let events_changed = ctx.tracker.observe(snap);
        let fp_changed = fp != ctx.fingerprint;
        ctx.snapshot = snap.clone();
        ctx.sync_pulse_timer(self.hwnd);

        if fp_changed || events_changed {
            ctx.fingerprint = fp;
            if IsWindowVisible(self.hwnd) != 0 {
                InvalidateRect(self.hwnd, std::ptr::null(), 0);
            }
        }
    }

    #[allow(clippy::missing_safety_doc)]
    pub unsafe fn destroy(&mut self) {
        if !self.hwnd.is_null() {
            KillTimer(self.hwnd, TIMER_PULSE_ID);
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut ModernCtx;
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
            self.hwnd = std::ptr::null_mut();
            if !ptr.is_null() {
                let _ = Box::from_raw(ptr);
            }
        }
    }
}

unsafe fn handle_button_click(hwnd: HWND, ctx: &mut ModernCtx, kind: ButtonKind, enabled: bool) {
    match kind {
        ButtonKind::ToggleTheme => {
            ctx.theme = ctx.theme.toggle();
            ctx.apply_dwm(hwnd);
            ctx.set_feedback(
                format!("已切换为{}", ctx.theme.label_zh()),
                EventLevel::Info,
            );
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        ButtonKind::TogglePause => {
            let next_pause = !ctx.snapshot.power_paused;
            ctx.set_feedback(
                if next_pause {
                    "已请求暂停防睡眠保护"
                } else {
                    "已请求恢复防睡眠保护"
                },
                if next_pause {
                    EventLevel::Warn
                } else {
                    EventLevel::Success
                },
            );
            SendMessageW(ctx.tray_hwnd, WM_COMMAND, CMD_TOGGLE_PAUSE, 0);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        ButtonKind::ManualHold => {
            // 无论开启自定义小时数弹窗还是取消，均交由 tray_hwnd 统一执行并在生效后由快照回写事件日志
            SendMessageW(ctx.tray_hwnd, WM_COMMAND, CMD_HOLD_CUSTOM, 0);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        ButtonKind::ToggleAutoResume => {
            SendMessageW(ctx.tray_hwnd, WM_COMMAND, CMD_TOGGLE_AUTO_RESUME, 0);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        ButtonKind::RetryNow => {
            if !enabled {
                ctx.set_feedback("当前没有可自动恢复的待恢复任务", EventLevel::Info);
                InvalidateRect(hwnd, std::ptr::null(), 0);
                return;
            }
            ctx.set_feedback("已触发待恢复任务立即执行 UIA 续跑", EventLevel::Success);
            SendMessageW(ctx.tray_hwnd, WM_COMMAND, CMD_RETRY_NOW, 0);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        ButtonKind::ToggleWaitMode => {
            // 严禁在 Windows 电源 API 返回前乐观提示成功：等待后台同步调用 API 后的真实快照反馈
            ctx.feedback_text = Some((
                "正在同步切换 Windows 电源策略...".to_string(),
                EventLevel::Info,
            ));
            SendMessageW(ctx.tray_hwnd, WM_COMMAND, CMD_TOGGLE_MODE_AB, 0);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        ButtonKind::OpenLog => {
            ctx.set_feedback("正在打开日志文件 agent-awake.log", EventLevel::Info);
            SendMessageW(ctx.tray_hwnd, WM_COMMAND, CMD_OPEN_LOG, 0);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        ButtonKind::ClearLogs => {
            SendMessageW(ctx.tray_hwnd, WM_COMMAND, CMD_CLEAR_LOGS, 0);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        ButtonKind::CreateResume => {
            SendMessageW(ctx.tray_hwnd, WM_COMMAND, CMD_CREATE_RESUME, 0);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        ButtonKind::ManagePending => {
            if !enabled {
                return;
            }
            SendMessageW(ctx.tray_hwnd, WM_COMMAND, CMD_MANAGE_PENDING, 0);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        ButtonKind::CancelPending => {
            if !enabled {
                return;
            }
            let msg = wide("确定要取消所有待恢复任务并清理对应的定时唤醒计划任务吗？");
            let cap = wide("Agent Awake — 确认取消待恢复任务");
            let ans = MessageBoxW(hwnd, msg.as_ptr(), cap.as_ptr(), MB_YESNO | MB_ICONQUESTION);
            if ans == IDYES {
                ctx.set_feedback("已取消所有待恢复任务", EventLevel::Warn);
                SendMessageW(ctx.tray_hwnd, WM_COMMAND, CMD_CANCEL_PENDING, 0);
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
        }
    }
}

unsafe extern "system" fn modern_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ModernCtx;
    if !ptr.is_null() {
        let ctx = &mut *ptr;
        match msg {
            WM_CLOSE => {
                // 关闭仅隐藏至托盘，同时立即停止呼吸定时器以保证 0% 后台 CPU
                ShowWindow(hwnd, SW_HIDE);
                ctx.sync_pulse_timer(hwnd);
                return 0;
            }
            WM_TIMER if wparam == TIMER_PULSE_ID => {
                if IsWindowVisible(hwnd) != 0 && ctx.needs_pulse() {
                    ctx.pulse_step = ctx.pulse_step.wrapping_add(1);
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                } else {
                    ctx.sync_pulse_timer(hwnd);
                }
                return 0;
            }
            WM_ERASEBKGND => return 1,
            WM_GETMINMAXINFO => {
                let mmi = &mut *(lparam as *mut MINMAXINFO);
                let scale = ctx.scale();
                mmi.ptMinTrackSize.x = (700.0 * scale).round() as i32;
                mmi.ptMinTrackSize.y = (700.0 * scale).round() as i32;
                return 0;
            }
            WM_DPICHANGED => {
                let new_dpi = (wparam & 0xFFFF) as u32;
                if new_dpi >= 96 {
                    ctx.dpi = new_dpi;
                }
                let suggested = &*(lparam as *const RECT);
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                InvalidateRect(hwnd, std::ptr::null(), 0);
                return 0;
            }
            WM_SIZE => {
                ctx.sync_pulse_timer(hwnd);
                InvalidateRect(hwnd, std::ptr::null(), 0);
                return 0;
            }
            WM_MOUSEMOVE => {
                if !ctx.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut tme);
                    ctx.tracking_mouse = true;
                }
                let x = (lparam & 0xFFFF) as i16 as f32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                let next_hover = ctx.hit_test(x, y).map(|(k, _)| k);
                if next_hover != ctx.hovered {
                    ctx.hovered = next_hover;
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                return 0;
            }
            WM_MOUSELEAVE => {
                ctx.tracking_mouse = false;
                if ctx.hovered.is_some() || ctx.pressed.is_some() {
                    ctx.hovered = None;
                    ctx.pressed = None;
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                return 0;
            }
            WM_SETCURSOR => {
                if (lparam & 0xFFFF) as u32 == HTCLIENT {
                    let over_enabled = ctx
                        .hovered
                        .is_some_and(|hk| ctx.buttons.iter().any(|b| b.kind == hk && b.enabled));
                    if over_enabled {
                        SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_HAND));
                        return 1;
                    }
                }
            }
            WM_LBUTTONDOWN => {
                let x = (lparam & 0xFFFF) as i16 as f32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                let hit = ctx.hit_test(x, y);
                ctx.pressed = hit.map(|(k, _)| k);
                if ctx.pressed.is_some() {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                return 0;
            }
            WM_LBUTTONUP => {
                let x = (lparam & 0xFFFF) as i16 as f32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                let prev_pressed = ctx.pressed.take();
                if let Some((kind, enabled)) = ctx.hit_test(x, y) {
                    if prev_pressed == Some(kind) {
                        handle_button_click(hwnd, ctx, kind, enabled);
                    }
                }
                InvalidateRect(hwnd, std::ptr::null(), 0);
                return 0;
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let w = (rc.right - rc.left).max(1);
                let h = (rc.bottom - rc.top).max(1);

                let mem_dc = CreateCompatibleDC(hdc);
                let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
                let old_bmp = SelectObject(mem_dc, mem_bmp as _);

                // 离屏缓存弥散背景层（仅在窗口尺寸或深浅主题变化时重算，避免每次呼吸重绘大面积径向光晕）
                let cache_key = (w, h, ctx.theme);
                if ctx.bg_cache_bmp.is_null() || ctx.bg_cache_key != cache_key {
                    if !ctx.bg_cache_bmp.is_null() {
                        DeleteObject(ctx.bg_cache_bmp as _);
                    }
                    let bg_dc = CreateCompatibleDC(hdc);
                    let bg_bmp = CreateCompatibleBitmap(hdc, w, h);
                    let old_bg = SelectObject(bg_dc, bg_bmp as _);
                    if let Some(bg_canvas) = Canvas::from_hdc(bg_dc) {
                        let pal = Palette::for_kind(ctx.theme);
                        let (wf, hf) = (w as f32, h as f32);
                        bg_canvas.fill_rect(RectF::new(0.0, 0.0, wf, hf), pal.window_bg);
                        bg_canvas.fill_radial_glow(
                            wf * 0.14,
                            hf * 0.08,
                            wf * 0.52,
                            hf * 0.44,
                            pal.bg_glow_tl,
                        );
                        bg_canvas.fill_radial_glow(
                            wf * 0.88,
                            hf * 0.10,
                            wf * 0.50,
                            hf * 0.44,
                            pal.bg_glow_tr,
                        );
                        bg_canvas.fill_radial_glow(
                            wf * 0.50,
                            hf * 0.94,
                            wf * 0.55,
                            hf * 0.30,
                            pal.bg_glow_bm,
                        );
                    }
                    SelectObject(bg_dc, old_bg);
                    DeleteDC(bg_dc);
                    ctx.bg_cache_bmp = bg_bmp;
                    ctx.bg_cache_key = cache_key;
                }

                // 毫秒级 BitBlt 拷贝缓存弥散背景
                if !ctx.bg_cache_bmp.is_null() {
                    let bg_dc = CreateCompatibleDC(hdc);
                    let old_bg = SelectObject(bg_dc, ctx.bg_cache_bmp as _);
                    BitBlt(mem_dc, 0, 0, w, h, bg_dc, 0, 0, SRCCOPY);
                    SelectObject(bg_dc, old_bg);
                    DeleteDC(bg_dc);
                }

                if let Some(canvas) = Canvas::from_hdc(mem_dc) {
                    paint_dashboard(&canvas, ctx, w as f32, h as f32);
                }

                BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
                SelectObject(mem_dc, old_bmp);
                DeleteObject(mem_bmp as _);
                DeleteDC(mem_dc);
                EndPaint(hwnd, &ps);
                return 0;
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[derive(Clone, Copy)]
struct BadgeStyle {
    fg: Color,
    bg: Color,
    border: Color,
    dot: Option<Color>,
    pulse: Option<f32>,
}

#[allow(clippy::too_many_arguments)]
fn draw_pill(
    c: &Canvas,
    x: f32,
    y: f32,
    h: f32,
    text: &str,
    font_px: f32,
    bold: bool,
    style: BadgeStyle,
    pad_x: f32,
    dot_r: f32,
    max_w: f32,
) -> f32 {
    let text_w = c.measure_text_width(text, font_px, bold);
    let dot_space = if style.dot.is_some() {
        dot_r * 2.0 + pad_x * 0.65
    } else {
        0.0
    };
    let w = (pad_x * 2.0 + dot_space + text_w).min(max_w).max(h);
    let rect = RectF::new(x, y, w, h);
    c.draw_rounded_rect(rect, h * 0.5, Some(style.bg), Some((style.border, 1.0)));

    if let Some(dc) = style.dot {
        c.draw_status_dot(x + pad_x + dot_r, y + h * 0.5, dot_r, dc, style.pulse);
        let text_x = x + pad_x + dot_space;
        let text_rect = RectF::new(text_x, y, (w - (text_x - x) - pad_x * 0.6).max(8.0), h);
        c.draw_text(
            text,
            text_rect,
            font_px,
            bold,
            style.fg,
            TextAlign::Near,
            TextAlign::Center,
        );
    } else {
        let text_rect = RectF::new(x + pad_x * 0.5, y, (w - pad_x).max(8.0), h);
        c.draw_text(
            text,
            text_rect,
            font_px,
            bold,
            style.fg,
            TextAlign::Center,
            TextAlign::Center,
        );
    }
    w
}

fn select_hero_state(snap: &StatusSnapshot) -> (HeroVisualState, &'static str, &'static str) {
    if snap.power_paused {
        return (
            HeroVisualState::Paused,
            "防睡眠保护已暂停",
            "已手动暂停防睡眠 · 系统按默认电源计划休眠",
        );
    }
    match snap.effective_power_state {
        EffectivePowerState::PowerRequestFailed => (
            HeroVisualState::Error,
            "电源请求失败",
            "Windows 电源 API 调用失败，请查看下方错误原因",
        ),
        EffectivePowerState::TemporaryKeepAwake => (
            HeroVisualState::TemporaryHold,
            "临时保持唤醒中",
            "Windows 系统睡眠已禁止，显示器允许正常关闭。",
        ),
        EffectivePowerState::ManualKeepAwake => (
            HeroVisualState::Active,
            "保持唤醒 · 允许息屏",
            "Windows 系统睡眠已禁止，显示器允许正常关闭。",
        ),
        EffectivePowerState::ResumeKeepAwake => (
            HeroVisualState::Active,
            "UIA 自动续跑中",
            "正在执行 Windows 原生 UIA 自动续跑，暂时保持系统唤醒。",
        ),
        EffectivePowerState::TaskKeepAwake => (
            HeroVisualState::Active,
            "防睡眠保护生效中",
            "AI 任务执行中 · Windows 系统睡眠已禁止，显示器允许正常关闭。",
        ),
        EffectivePowerState::AutoIdle => {
            if snap.tray_color == TrayColor::Red {
                (
                    HeroVisualState::Error,
                    "检测或续跑需要关注",
                    "请查看下方待恢复状态、诊断事件或日志文件",
                )
            } else if snap.tray_color == TrayColor::Yellow {
                (
                    HeroVisualState::RecoveryPending,
                    "额度暂停 · 等待自动恢复",
                    "当前允许系统节能睡眠，额度恢复后将唤醒并通过 UIA 自动继续",
                )
            } else {
                (
                    HeroVisualState::Idle,
                    "空闲 · 允许系统睡眠",
                    "所有 AI 任务均已空闲 · 已恢复 Windows 原有睡眠策略",
                )
            }
        }
    }
}

fn select_agent_visual_state(summary: &crate::models::AgentSummary) -> AgentCardVisualState {
    if summary.state_label.contains("复核") {
        AgentCardVisualState::FinishingReview
    } else if summary.running {
        AgentCardVisualState::Active
    } else if summary.state_label.contains("额度") {
        AgentCardVisualState::WaitingQuota
    } else {
        AgentCardVisualState::Idle
    }
}

fn event_category_style(pal: &Palette, category: &str, level: EventLevel) -> BadgeStyle {
    let (fg, bg, border) = match category {
        "操作" => (pal.blue, pal.blue_bg, pal.blue_border),
        "状态" | "系统" | "Codex" | "Antigravity" | "模式" => {
            (pal.indigo, pal.indigo_bg, pal.indigo_border)
        }
        "防睡眠" | "电源" => (pal.green, pal.green_bg, pal.green_border),
        "定时唤醒" | "唤醒" | "续跑" => (pal.purple, pal.purple_bg, pal.purple_border),
        "异常" => (pal.red, pal.red_bg, pal.red_border),
        _ => match level {
            EventLevel::Success => (pal.green, pal.green_bg, pal.green_border),
            EventLevel::Info => (pal.blue, pal.blue_bg, pal.blue_border),
            EventLevel::Warn => (pal.yellow, pal.yellow_bg, pal.yellow_border),
            EventLevel::Error => (pal.red, pal.red_bg, pal.red_border),
        },
    };
    BadgeStyle {
        fg,
        bg,
        border,
        dot: None,
        pulse: None,
    }
}

fn paint_dashboard(c: &Canvas, ctx: &mut ModernCtx, w: f32, h: f32) {
    let pal = Palette::for_kind(ctx.theme);
    let scale = ctx.scale();
    let s = move |v: f32| (v * scale).round();
    let snap = ctx.snapshot.clone();
    let pulse = ctx.pulse_value();
    ctx.buttons.clear();

    // 弥散氛围背景已通过离屏缓存 BitBlt 预填充至 mem_dc

    let pad = s(18.0);
    let gap = s(12.0);
    let radius = s(12.0);
    let content_w = (w - pad * 2.0).max(s(420.0));

    // =========================================================================
    // 1. 顶部品牌栏（轻量通透）
    // =========================================================================
    let header_h = s(58.0);
    c.fill_rect(RectF::new(0.0, 0.0, w, header_h), pal.header_bg);
    c.draw_line(0.0, header_h - 1.0, w, header_h - 1.0, 1.0, pal.divider);

    let logo_sz = s(34.0) as i32;
    let logo_y = ((header_h - logo_sz as f32) * 0.5).round() as i32;
    if let Some(logo) = &ctx.logo {
        c.draw_bitmap(logo, pad as i32, logo_y, logo_sz, logo_sz);
    }

    let brand_x = pad + logo_sz as f32 + s(11.0);
    c.draw_text(
        "Agent Awake",
        RectF::new(brand_x, s(9.0), s(210.0), s(22.0)),
        s(16.5),
        true,
        pal.text_primary,
        TextAlign::Near,
        TextAlign::Center,
    );
    c.draw_text(
        &format!("智能防睡眠与自动续跑  ·  v{}", snap.version),
        RectF::new(brand_x, s(32.0), s(260.0), s(17.0)),
        s(11.0),
        false,
        pal.text_muted,
        TextAlign::Near,
        TextAlign::Center,
    );

    // 主题切换按钮（带日/月线性图标）
    let theme_btn_w = s(84.0);
    let theme_btn_h = s(28.0);
    let theme_btn_x = w - pad - theme_btn_w;
    let theme_btn_y = (header_h - theme_btn_h) * 0.5;
    let theme_rect = RectF::new(theme_btn_x, theme_btn_y, theme_btn_w, theme_btn_h);
    let theme_bg = if ctx.pressed == Some(ButtonKind::ToggleTheme) {
        pal.outline_pressed
    } else if ctx.hovered == Some(ButtonKind::ToggleTheme) {
        pal.outline_hover
    } else {
        pal.outline_bg
    };
    c.draw_rounded_rect(
        theme_rect,
        s(8.0),
        Some(theme_bg),
        Some((pal.outline_border, 1.0)),
    );
    let theme_icon = if ctx.theme == ThemeKind::Dark {
        VectorIcon::Sun
    } else {
        VectorIcon::Moon
    };
    c.draw_vector_icon(
        theme_icon,
        theme_btn_x + s(18.0),
        theme_btn_y + theme_btn_h * 0.5,
        s(13.0),
        pal.text_secondary,
    );
    c.draw_text(
        if ctx.theme == ThemeKind::Dark {
            "浅色"
        } else {
            "深色"
        },
        RectF::new(
            theme_btn_x + s(27.0),
            theme_btn_y,
            theme_btn_w - s(32.0),
            theme_btn_h,
        ),
        s(11.5),
        false,
        pal.text_primary,
        TextAlign::Center,
        TextAlign::Center,
    );
    ctx.buttons.push(HitButton {
        kind: ButtonKind::ToggleTheme,
        rect: theme_rect,
        enabled: true,
    });

    // 顶部右上精简总状态徽章
    let top_badge = overall_status_badge(&snap);
    let top_style = if snap.power_paused {
        BadgeStyle {
            fg: pal.yellow,
            bg: pal.yellow_bg,
            border: pal.yellow_border,
            dot: Some(pal.yellow),
            pulse: None,
        }
    } else {
        match snap.tray_color {
            TrayColor::Green => BadgeStyle {
                fg: pal.green,
                bg: pal.green_bg,
                border: pal.green_border,
                dot: Some(pal.green),
                pulse: Some(pulse),
            },
            TrayColor::Gray => BadgeStyle {
                fg: pal.gray,
                bg: pal.gray_bg,
                border: pal.gray_border,
                dot: Some(pal.gray),
                pulse: None,
            },
            TrayColor::Yellow => BadgeStyle {
                fg: pal.yellow,
                bg: pal.yellow_bg,
                border: pal.yellow_border,
                dot: Some(pal.yellow),
                pulse: Some(pulse),
            },
            TrayColor::Red => BadgeStyle {
                fg: pal.red,
                bg: pal.red_bg,
                border: pal.red_border,
                dot: Some(pal.red),
                pulse: None,
            },
        }
    };
    let tb_h = s(27.0);
    let tb_est = (c.measure_text_width(top_badge, s(11.5), true) + s(32.0)).min(s(210.0));
    let tb_x = (theme_btn_x - s(10.0) - tb_est).max(brand_x + s(210.0));
    draw_pill(
        c,
        tb_x,
        (header_h - tb_h) * 0.5,
        tb_h,
        top_badge,
        s(11.5),
        true,
        top_style,
        s(9.0),
        s(3.5),
        (theme_btn_x - s(10.0) - tb_x).max(s(80.0)),
    );

    let mut y = header_h + s(14.0);

    // =========================================================================
    // 2. 第一行：主视觉 Hero Card（状态驱动：空闲浅色放松 / 运行深色强状态 / 临时保持暖色提醒）
    // =========================================================================
    let hero_h = s(126.0);
    let hero_r = s(14.0);
    let hero_rect = RectF::new(pad, y, content_w, hero_h);
    let (hero_state, hero_headline, hero_sub_default) = select_hero_state(&snap);
    let hero = HeroTheme::for_state(ctx.theme, hero_state);

    // 柔和底部投影
    c.draw_rounded_rect(
        RectF::new(hero_rect.x, hero_rect.y + s(4.0), hero_rect.w, hero_rect.h),
        hero_r,
        Some(hero.shadow),
        None,
    );
    // 多段动态渐变主体
    c.fill_rounded_gradient(hero_rect, hero_r, &hero.stops, 24.0);
    // 卡片内裁剪：右上微光 + 可选对比度保护蒙层 + 顶部 1px 玻璃高光
    c.with_rounded_clip(hero_rect, hero_r, || {
        c.fill_radial_glow(
            hero_rect.x + hero_rect.w * 0.86,
            hero_rect.y + hero_rect.h * 0.14,
            hero_rect.w * 0.34,
            hero_rect.h * 0.85,
            hero.glow_tr,
        );
        if (hero.scrim.0 >> 24) > 0 {
            c.fill_rect(hero_rect, hero.scrim);
        }
        c.draw_line(
            hero_rect.x + hero_r,
            hero_rect.y + 1.0,
            hero_rect.x + hero_rect.w - hero_r,
            hero_rect.y + 1.0,
            1.0,
            hero.specular,
        );
    });
    c.draw_rounded_rect(hero_rect, hero_r, None, Some((hero.border, 1.0)));

    // Hero 左侧主信息区
    let hx = hero_rect.x + s(18.0);
    let hero_left_w = (content_w * 0.50).max(s(260.0));
    let hero_pulse = if matches!(
        hero_state,
        HeroVisualState::Active | HeroVisualState::TemporaryHold | HeroVisualState::RecoveryPending
    ) {
        Some(pulse)
    } else {
        None
    };
    c.draw_status_dot(hx + s(5.0), y + s(21.0), s(4.2), hero.dot, hero_pulse);
    c.draw_text(
        "系统防睡眠总览",
        RectF::new(hx + s(16.0), y + s(12.0), s(160.0), s(18.0)),
        s(11.5),
        true,
        hero.kicker_fg,
        TextAlign::Near,
        TextAlign::Center,
    );
    c.draw_text(
        hero_headline,
        RectF::new(hx, y + s(34.0), hero_left_w, s(32.0)),
        s(21.0),
        true,
        hero.headline_fg,
        TextAlign::Near,
        TextAlign::Center,
    );
    let reason_line = if snap.prevent_reason.is_empty() {
        hero_sub_default.to_string()
    } else {
        snap.prevent_reason.clone()
    };
    c.draw_text(
        &reason_line,
        RectF::new(hx, y + s(70.0), hero_left_w, s(20.0)),
        s(12.0),
        false,
        hero.sub_fg,
        TextAlign::Near,
        TextAlign::Center,
    );
    c.draw_text(
        &format!(
            "最后更新 {}  ·  仅阻止系统自动睡眠，允许息屏与锁屏",
            short_time(snap.updated_at)
        ),
        RectF::new(hx, y + s(95.0), hero_left_w + s(20.0), s(18.0)),
        s(10.5),
        false,
        hero.meta_fg,
        TextAlign::Near,
        TextAlign::Center,
    );

    // Hero 右侧 3 个磨砂指标小卡片（浅色空闲态呈清透磨砂白，深色激活态呈深色半透明玻璃）
    let tiles_x = hx + hero_left_w + s(10.0);
    let tiles_w = (hero_rect.x + hero_rect.w - s(16.0) - tiles_x).max(s(220.0));
    let tile_gap = s(8.0);
    let tile_w = (tiles_w - tile_gap * 2.0) / 3.0;
    let tile_y = y + s(16.0);
    let tile_h = hero_h - s(32.0);

    // Tile 1: 有效任务数
    let t1 = RectF::new(tiles_x, tile_y, tile_w, tile_h);
    c.draw_rounded_rect(
        t1,
        s(10.0),
        Some(hero.tile_bg),
        Some((hero.tile_border, 1.0)),
    );
    c.draw_text(
        "有效任务",
        RectF::new(t1.x + s(10.0), t1.y + s(10.0), t1.w - s(20.0), s(16.0)),
        s(11.0),
        false,
        hero.tile_label_fg,
        TextAlign::Near,
        TextAlign::Center,
    );
    c.draw_text(
        &format!("{}", snap.total_active_tasks),
        RectF::new(t1.x + s(10.0), t1.y + s(30.0), t1.w - s(20.0), s(34.0)),
        s(26.0),
        true,
        if snap.total_active_tasks > 0 {
            hero.tile_kpi_fg
        } else {
            hero.tile_val_fg
        },
        TextAlign::Near,
        TextAlign::Center,
    );
    c.draw_text(
        if snap.total_active_tasks > 0 {
            "个任务运行中"
        } else {
            "全部空闲"
        },
        RectF::new(t1.x + s(10.0), t1.y + s(68.0), t1.w - s(20.0), s(16.0)),
        s(10.5),
        false,
        hero.tile_sub_fg,
        TextAlign::Near,
        TextAlign::Center,
    );

    // Tile 2: 检测来源
    let t2 = RectF::new(tiles_x + tile_w + tile_gap, tile_y, tile_w, tile_h);
    c.draw_rounded_rect(
        t2,
        s(10.0),
        Some(hero.tile_bg),
        Some((hero.tile_border, 1.0)),
    );
    c.draw_text(
        "检测来源",
        RectF::new(t2.x + s(10.0), t2.y + s(10.0), t2.w - s(20.0), s(16.0)),
        s(11.0),
        false,
        hero.tile_label_fg,
        TextAlign::Near,
        TextAlign::Center,
    );
    let hero_src = if snap.detection_sources.is_empty() {
        "无活跃信号".to_string()
    } else {
        snap.detection_sources.join(" · ")
    };
    c.draw_text(
        &hero_src,
        RectF::new(t2.x + s(10.0), t2.y + s(34.0), t2.w - s(20.0), s(26.0)),
        s(12.5),
        true,
        hero.tile_val_fg,
        TextAlign::Near,
        TextAlign::Center,
    );
    c.draw_text(
        if snap.detection_sources.is_empty() {
            "监听待命中"
        } else {
            "可靠信号源"
        },
        RectF::new(t2.x + s(10.0), t2.y + s(68.0), t2.w - s(20.0), s(16.0)),
        s(10.5),
        false,
        hero.tile_sub_fg,
        TextAlign::Near,
        TextAlign::Center,
    );

    // Tile 3: 临时保持
    let t3 = RectF::new(tiles_x + (tile_w + tile_gap) * 2.0, tile_y, tile_w, tile_h);
    c.draw_rounded_rect(
        t3,
        s(10.0),
        Some(hero.tile_bg),
        Some((hero.tile_border, 1.0)),
    );
    c.draw_text(
        "临时保持",
        RectF::new(t3.x + s(10.0), t3.y + s(10.0), t3.w - s(20.0), s(16.0)),
        s(11.0),
        false,
        hero.tile_label_fg,
        TextAlign::Near,
        TextAlign::Center,
    );
    let (hold_val, hold_sub) = match snap.manual_hold_until {
        Some(until) if !until.is_finite() || until <= 0.0 => {
            ("持续保持".to_string(), "手动取消前生效".to_string())
        }
        Some(until) => (
            format_temp_hold_remaining(&snap),
            format!("预计 {} 结束", short_hm(until)),
        ),
        None => ("未开启".to_string(), "点击下方自定义".to_string()),
    };
    c.draw_text(
        &hold_val,
        RectF::new(t3.x + s(10.0), t3.y + s(34.0), t3.w - s(20.0), s(26.0)),
        s(13.5),
        true,
        if snap.manual_hold_until.is_some() {
            hero.tile_kpi_fg
        } else {
            hero.tile_val_fg
        },
        TextAlign::Near,
        TextAlign::Center,
    );
    c.draw_text(
        &hold_sub,
        RectF::new(t3.x + s(10.0), t3.y + s(68.0), t3.w - s(20.0), s(16.0)),
        s(10.5),
        false,
        hero.tile_sub_fg,
        TextAlign::Near,
        TextAlign::Center,
    );

    y += hero_h + gap;

    // =========================================================================
    // 3. 第二行：双 Agent 品牌色差异化玻璃卡片（Codex 青绿 | Antigravity 蓝紫粉）
    // =========================================================================
    let agent_h = s(134.0);
    let half_w = (content_w - gap) * 0.5;

    let codex_task_title_owned = snap
        .tasks
        .iter()
        .find(|t| t.agent == AgentKind::Codex)
        .map(|t| match t.execution_mode {
            Some(mode) => format!("[{}] {}", mode.badge_zh(), t.title),
            None => t.title.clone(),
        });
    let codex_task_title = codex_task_title_owned.as_deref();
    let agy_task_title = snap
        .tasks
        .iter()
        .find(|t| t.agent == AgentKind::Antigravity)
        .map(|t| t.title.as_str());

    draw_brand_agent_card(
        c,
        &pal,
        &pal.codex_card,
        RectF::new(pad, y, half_w, agent_h),
        "OpenAI Codex",
        &snap.codex,
        codex_task_title,
        pulse,
        &s,
        radius,
    );
    draw_brand_agent_card(
        c,
        &pal,
        &pal.agy_card,
        RectF::new(pad + half_w + gap, y, half_w, agent_h),
        "Google Antigravity",
        &snap.antigravity,
        agy_task_title,
        pulse,
        &s,
        radius,
    );

    y += agent_h + gap;

    // =========================================================================
    // 4. 第三行：额度恢复与自动续跑玻璃卡片
    // =========================================================================
    let resume_h = s(134.0);
    let resume_rect = RectF::new(pad, y, content_w, resume_h);
    c.draw_glass_card(
        resume_rect,
        radius,
        pal.card_bg,
        pal.card_bg_bottom,
        pal.card_border_start,
        pal.card_border_end,
        pal.card_specular,
        pal.card_shadow,
        None,
    );

    let pending = active_pending_resumes(&snap);
    c.draw_text(
        "额度恢复与自动续跑",
        RectF::new(pad + s(16.0), y + s(9.0), s(190.0), s(20.0)),
        s(12.5),
        true,
        pal.text_secondary,
        TextAlign::Near,
        TextAlign::Center,
    );

    if !pending.is_empty() {
        let cancel_w = s(72.0);
        let manage_w = s(76.0);
        let create_w = s(84.0);
        let btn_h = s(22.0);
        let cancel_rect = RectF::new(
            pad + content_w - s(16.0) - cancel_w,
            y + s(8.0),
            cancel_w,
            btn_h,
        );
        let manage_rect = RectF::new(
            cancel_rect.x - s(6.0) - manage_w,
            y + s(8.0),
            manage_w,
            btn_h,
        );
        let create_rect = RectF::new(
            manage_rect.x - s(6.0) - create_w,
            y + s(8.0),
            create_w,
            btn_h,
        );

        let cr_bg = if ctx.hovered == Some(ButtonKind::CreateResume)
            || ctx.pressed == Some(ButtonKind::CreateResume)
        {
            pal.green_bg
        } else {
            pal.card_subtle_bg
        };
        c.draw_rounded_rect(
            create_rect,
            s(6.0),
            Some(cr_bg),
            Some((pal.green_border, 1.0)),
        );
        c.draw_text(
            "+ 新建任务",
            create_rect,
            s(11.0),
            true,
            pal.green,
            TextAlign::Center,
            TextAlign::Center,
        );
        ctx.buttons.push(HitButton {
            kind: ButtonKind::CreateResume,
            rect: create_rect,
            enabled: true,
        });

        let m_bg = if ctx.hovered == Some(ButtonKind::ManagePending)
            || ctx.pressed == Some(ButtonKind::ManagePending)
        {
            pal.blue_bg
        } else {
            pal.card_subtle_bg
        };
        c.draw_rounded_rect(
            manage_rect,
            s(6.0),
            Some(m_bg),
            Some((pal.blue_border, 1.0)),
        );
        c.draw_text(
            "管理任务",
            manage_rect,
            s(11.0),
            true,
            pal.blue,
            TextAlign::Center,
            TextAlign::Center,
        );
        ctx.buttons.push(HitButton {
            kind: ButtonKind::ManagePending,
            rect: manage_rect,
            enabled: true,
        });

        let bg = if ctx.hovered == Some(ButtonKind::CancelPending)
            || ctx.pressed == Some(ButtonKind::CancelPending)
        {
            pal.red_bg
        } else {
            pal.card_subtle_bg
        };
        c.draw_rounded_rect(cancel_rect, s(6.0), Some(bg), Some((pal.red_border, 1.0)));
        c.draw_text(
            "取消全部",
            cancel_rect,
            s(11.0),
            false,
            pal.red,
            TextAlign::Center,
            TextAlign::Center,
        );
        ctx.buttons.push(HitButton {
            kind: ButtonKind::CancelPending,
            rect: cancel_rect,
            enabled: true,
        });
    } else {
        let create_w = s(88.0);
        let btn_h = s(22.0);
        let create_rect = RectF::new(
            pad + content_w - s(16.0) - create_w,
            y + s(8.0),
            create_w,
            btn_h,
        );
        let cr_bg = if ctx.hovered == Some(ButtonKind::CreateResume)
            || ctx.pressed == Some(ButtonKind::CreateResume)
        {
            pal.green_bg
        } else {
            pal.card_subtle_bg
        };
        c.draw_rounded_rect(
            create_rect,
            s(6.0),
            Some(cr_bg),
            Some((pal.green_border, 1.0)),
        );
        c.draw_text(
            "+ 新建任务",
            create_rect,
            s(11.0),
            true,
            pal.green,
            TextAlign::Center,
            TextAlign::Center,
        );
        ctx.buttons.push(HitButton {
            kind: ButtonKind::CreateResume,
            rect: create_rect,
            enabled: true,
        });
        c.draw_text(
            "Windows 原生 UIA · 定时唤醒 · 严格核验",
            RectF::new(
                pad + s(165.0),
                y + s(9.0),
                content_w - s(188.0) - create_w,
                s(20.0),
            ),
            s(10.8),
            false,
            pal.text_muted,
            TextAlign::Far,
            TextAlign::Center,
        );
    }

    c.draw_line(
        pad + s(16.0),
        y + s(34.0),
        pad + content_w - s(16.0),
        y + s(34.0),
        1.0,
        pal.divider,
    );

    let r_left_x = pad + s(16.0);
    let r_mid_x = pad + content_w * 0.47;
    let r_row1_y = y + s(43.0);
    let r_row2_y = y + s(72.0);

    // Row 1 Left: 待恢复任务（关键数字高亮）
    c.draw_text(
        "待恢复任务：",
        RectF::new(r_left_x, r_row1_y, s(82.0), s(22.0)),
        s(12.0),
        false,
        pal.text_muted,
        TextAlign::Near,
        TextAlign::Center,
    );
    if pending.is_empty() {
        draw_pill(
            c,
            r_left_x + s(80.0),
            r_row1_y,
            s(22.0),
            "无待恢复任务",
            s(11.0),
            false,
            BadgeStyle {
                fg: pal.gray,
                bg: pal.gray_bg,
                border: pal.gray_border,
                dot: None,
                pulse: None,
            },
            s(8.0),
            0.0,
            s(120.0),
        );
    } else {
        let first = pending[0];
        let count_str = format!("{} 个", pending.len());
        c.draw_text(
            &count_str,
            RectF::new(r_left_x + s(80.0), r_row1_y - s(1.0), s(46.0), s(24.0)),
            s(15.0),
            true,
            pal.yellow,
            TextAlign::Near,
            TextAlign::Center,
        );
        let first_title = first
            .bound_session_title
            .as_deref()
            .or(first.target_session_title.as_deref())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(&first.minimal_context);
        let short_t: String = first_title.chars().take(12).collect();
        let pending_pill = format!("{} · {}", short_t, first.status.label_zh());
        let is_err_pill = first.status.is_hard_attention();
        let is_running_pill = matches!(
            first.status,
            ResumeStatus::Running | ResumeStatus::VerifyingGeneration | ResumeStatus::ResumeSent
        );
        let pill_style = if is_err_pill {
            BadgeStyle {
                fg: pal.red,
                bg: pal.red_bg,
                border: pal.red_border,
                dot: Some(pal.red),
                pulse: None,
            }
        } else if is_running_pill {
            BadgeStyle {
                fg: pal.green,
                bg: pal.green_bg,
                border: pal.green_border,
                dot: Some(pal.green),
                pulse: Some(pulse),
            }
        } else {
            BadgeStyle {
                fg: pal.yellow,
                bg: pal.yellow_bg,
                border: pal.yellow_border,
                dot: Some(pal.yellow),
                pulse: Some(pulse),
            }
        };
        draw_pill(
            c,
            r_left_x + s(122.0),
            r_row1_y,
            s(22.0),
            &pending_pill,
            s(10.8),
            true,
            pill_style,
            s(8.0),
            s(3.0),
            (r_mid_x - (r_left_x + s(128.0))).max(s(90.0)),
        );
    }

    // Row 1 Right: 预计恢复时间
    c.draw_text(
        "预计恢复时间：",
        RectF::new(r_mid_x, r_row1_y, s(92.0), s(22.0)),
        s(12.0),
        false,
        pal.text_muted,
        TextAlign::Near,
        TextAlign::Center,
    );
    let eta_text = snap
        .next_resume_at
        .map(format_local_time)
        .unwrap_or_else(|| "无".to_string());
    c.draw_text(
        &eta_text,
        RectF::new(
            r_mid_x + s(90.0),
            r_row1_y,
            pad + content_w - s(16.0) - (r_mid_x + s(90.0)),
            s(22.0),
        ),
        s(12.0),
        snap.next_resume_at.is_some(),
        if snap.next_resume_at.is_some() {
            pal.yellow
        } else {
            pal.text_secondary
        },
        TextAlign::Near,
        TextAlign::Center,
    );

    // Row 2 Left: 自动续跑状态
    c.draw_text(
        "自动续跑：",
        RectF::new(r_left_x, r_row2_y, s(82.0), s(22.0)),
        s(12.0),
        false,
        pal.text_muted,
        TextAlign::Near,
        TextAlign::Center,
    );
    draw_pill(
        c,
        r_left_x + s(80.0),
        r_row2_y,
        s(22.0),
        if snap.auto_resume_enabled {
            "已启用"
        } else {
            "已关闭"
        },
        s(11.0),
        true,
        if snap.auto_resume_enabled {
            BadgeStyle {
                fg: pal.green,
                bg: pal.green_bg,
                border: pal.green_border,
                dot: Some(pal.green),
                pulse: None,
            }
        } else {
            BadgeStyle {
                fg: pal.gray,
                bg: pal.gray_bg,
                border: pal.gray_border,
                dot: Some(pal.gray),
                pulse: None,
            }
        },
        s(8.0),
        s(3.0),
        s(100.0),
    );

    // Row 2 Right: 睡眠等待策略（与 Codex 运行模式明确区分）
    c.draw_text(
        "睡眠策略：",
        RectF::new(r_mid_x, r_row2_y, s(70.0), s(22.0)),
        s(12.0),
        false,
        pal.text_muted,
        TextAlign::Near,
        TextAlign::Center,
    );
    draw_pill(
        c,
        r_mid_x + s(68.0),
        r_row2_y,
        s(22.0),
        snap.quota_wait_mode.label_zh(),
        s(11.0),
        false,
        BadgeStyle {
            fg: pal.blue,
            bg: pal.blue_bg,
            border: pal.blue_border,
            dot: None,
            pulse: None,
        },
        s(8.0),
        0.0,
        pad + content_w - s(16.0) - (r_mid_x + s(68.0)),
    );

    // Row 3: 统一单一运行模式（Desktop UIA 自动续跑，无 CLI，无 Fork）
    let r_row3_y = y + s(101.0);
    c.draw_text(
        "运行模式：",
        RectF::new(r_left_x, r_row3_y, s(82.0), s(24.0)),
        s(12.0),
        false,
        pal.text_muted,
        TextAlign::Near,
        TextAlign::Center,
    );
    let mode_x = r_left_x + s(80.0);
    let mode_w = draw_pill(
        c,
        mode_x,
        r_row3_y,
        s(23.0),
        "Desktop UIA 自动续跑",
        s(11.0),
        true,
        BadgeStyle {
            fg: pal.tint_indigo_fg,
            bg: pal.tint_indigo_bg,
            border: pal.tint_indigo_border,
            dot: Some(pal.tint_indigo_fg),
            pulse: None,
        },
        s(10.0),
        s(3.0),
        s(186.0),
    );
    let note_x = mode_x + mode_w + s(10.0);
    c.draw_text(
        "通过 Windows 原生 UI Automation 操作原会话，不使用 CLI，不创建 Fork。",
        RectF::new(
            note_x,
            r_row3_y,
            (pad + content_w - s(16.0) - note_x).max(s(120.0)),
            s(23.0),
        ),
        s(10.6),
        false,
        pal.text_muted,
        TextAlign::Near,
        TextAlign::Center,
    );

    y += resume_h + gap;

    // =========================================================================
    // 5. 第四行：主次分明快捷操作区（唯一渐变主按钮 + 浅彩次按钮 + Toggle Switch + 低强调描边按钮）
    // =========================================================================
    let actions_h = s(126.0);
    let actions_rect = RectF::new(pad, y, content_w, actions_h);
    c.draw_glass_card(
        actions_rect,
        radius,
        pal.card_bg,
        pal.card_bg_bottom,
        pal.card_border_start,
        pal.card_border_end,
        pal.card_specular,
        pal.card_shadow,
        None,
    );

    let retryable = has_retryable_resume(&snap);
    c.draw_text(
        "快捷操作",
        RectF::new(pad + s(16.0), y + s(9.0), s(120.0), s(20.0)),
        s(12.5),
        true,
        pal.text_secondary,
        TextAlign::Near,
        TextAlign::Center,
    );
    c.draw_text(
        if retryable {
            "存在待恢复任务，可点击「立即尝试恢复」手动重试"
        } else {
            "所有控制指令与系统托盘菜单实时同步"
        },
        RectF::new(pad + s(130.0), y + s(9.0), content_w - s(146.0), s(20.0)),
        s(11.0),
        false,
        if retryable {
            pal.yellow
        } else {
            pal.text_muted
        },
        TextAlign::Far,
        TextAlign::Center,
    );

    let ax = pad + s(16.0);
    let aw = content_w - s(32.0);
    let b_gap_x = s(10.0);
    let b_gap_y = s(10.0);
    let col1_w = (aw - b_gap_x * 2.0) * 0.37;
    let col2_w = (aw - b_gap_x * 2.0) * 0.315;
    let col3_w = aw - b_gap_x * 2.0 - col1_w - col2_w;
    let row1_y = y + s(35.0);
    let row_h = s(37.0);
    let row2_y = row1_y + row_h + b_gap_y;
    let br = s(9.0);

    // (1) 唯一主视觉按钮：暂停防睡眠 / 恢复防睡眠（实心高亮渐变 #2563EB → #06B6D4）
    let primary_rect = RectF::new(ax, row1_y, col1_w, row_h);
    let prim_hover = ctx.hovered == Some(ButtonKind::TogglePause);
    let prim_press = ctx.pressed == Some(ButtonKind::TogglePause);
    let (pa, pb) = if snap.power_paused {
        // 暂停态提示用户点击恢复：使用亮翡翠-青渐变保持醒目且语义清晰
        if prim_hover {
            (Color::rgb(16, 185, 129), Color::rgb(34, 211, 238))
        } else {
            (Color::rgb(5, 150, 105), Color::rgb(6, 182, 212))
        }
    } else if prim_hover {
        (pal.primary_hover_a, pal.primary_hover_b)
    } else {
        (pal.primary_grad_a, pal.primary_grad_b)
    };
    let prim_draw = if prim_press {
        RectF::new(
            primary_rect.x,
            primary_rect.y + 1.0,
            primary_rect.w,
            primary_rect.h,
        )
    } else {
        primary_rect
    };
    c.draw_rounded_rect(
        RectF::new(prim_draw.x, prim_draw.y + s(2.0), prim_draw.w, prim_draw.h),
        br,
        Some(Color::rgba(
            37,
            99,
            235,
            if ctx.theme == ThemeKind::Dark { 62 } else { 44 },
        )),
        None,
    );
    c.fill_rounded_gradient(prim_draw, br, &[pa, pb], 12.0);
    c.draw_rounded_rect(
        prim_draw,
        br,
        None,
        Some((Color::rgba(255, 255, 255, 58), 1.0)),
    );
    let prim_label = if snap.power_paused {
        "恢复防睡眠保护"
    } else {
        "暂停防睡眠"
    };
    let prim_icon = if snap.power_paused {
        VectorIcon::Play
    } else {
        VectorIcon::Pause
    };
    draw_icon_label_centered(
        c,
        prim_draw,
        prim_icon,
        prim_label,
        s(12.5),
        true,
        pal.primary_text,
        s(13.5),
        s(7.0),
    );
    ctx.buttons.push(HitButton {
        kind: ButtonKind::TogglePause,
        rect: primary_rect,
        enabled: true,
    });

    // (2) 高频次要浅彩按钮 1：临时保持 1 小时 / 取消临时保活
    let hold_rect = RectF::new(ax + col1_w + b_gap_x, row1_y, col2_w, row_h);
    let hold_active = snap.manual_hold_until.is_some();
    let hold_hover = ctx.hovered == Some(ButtonKind::ManualHold);
    let hold_bg = if hold_active {
        if hold_hover {
            Color::rgba(234, 88, 12, 68)
        } else {
            Color::rgba(234, 88, 12, 46)
        }
    } else if hold_hover {
        pal.tint_cyan_hover
    } else {
        pal.tint_cyan_bg
    };
    let hold_border = if hold_active {
        Color::rgba(251, 146, 60, 140)
    } else {
        pal.tint_cyan_border
    };
    let hold_fg = if hold_active {
        if ctx.theme == ThemeKind::Dark {
            Color::rgb(254, 215, 170)
        } else {
            Color::rgb(194, 65, 12)
        }
    } else {
        pal.tint_cyan_fg
    };
    c.draw_rounded_rect(hold_rect, br, Some(hold_bg), Some((hold_border, 1.0)));
    draw_icon_label_centered(
        c,
        hold_rect,
        VectorIcon::Clock,
        if hold_active {
            "取消临时保活"
        } else {
            "自定义临时保持"
        },
        s(12.0),
        hold_active,
        hold_fg,
        s(13.0),
        s(6.0),
    );
    ctx.buttons.push(HitButton {
        kind: ButtonKind::ManualHold,
        rect: hold_rect,
        enabled: true,
    });

    // (3) 高频次要浅彩按钮 2：切换等待模式 (当前 A/B)
    let mode_rect = RectF::new(ax + col1_w + col2_w + b_gap_x * 2.0, row1_y, col3_w, row_h);
    let mode_hover = ctx.hovered == Some(ButtonKind::ToggleWaitMode);
    let mode_bg = if mode_hover {
        pal.tint_indigo_hover
    } else {
        pal.tint_indigo_bg
    };
    c.draw_rounded_rect(
        mode_rect,
        br,
        Some(mode_bg),
        Some((pal.tint_indigo_border, 1.0)),
    );
    let mode_btn_label = if snap.quota_wait_mode == QuotaWaitMode::EnergySaving {
        "切换睡眠策略（节能）"
    } else {
        "切换睡眠策略（保活）"
    };
    draw_icon_label_centered(
        c,
        mode_rect,
        VectorIcon::ModeSwitch,
        mode_btn_label,
        s(12.0),
        false,
        pal.tint_indigo_fg,
        s(13.0),
        s(6.0),
    );
    ctx.buttons.push(HitButton {
        kind: ButtonKind::ToggleWaitMode,
        rect: mode_rect,
        enabled: true,
    });

    // (4) 自动续跑 Toggle Switch（拨动开关分组）
    let sw_rect = RectF::new(ax, row2_y, col1_w, row_h);
    let sw_hover = ctx.hovered == Some(ButtonKind::ToggleAutoResume);
    c.draw_rounded_rect(
        sw_rect,
        br,
        Some(if sw_hover {
            pal.outline_hover
        } else {
            pal.card_subtle_bg
        }),
        Some((
            if snap.auto_resume_enabled {
                pal.green_border
            } else {
                pal.outline_border
            },
            1.0,
        )),
    );
    c.draw_text(
        "自动续跑",
        RectF::new(sw_rect.x + s(12.0), sw_rect.y, s(74.0), sw_rect.h),
        s(12.0),
        true,
        pal.text_primary,
        TextAlign::Near,
        TextAlign::Center,
    );
    c.draw_text(
        if snap.auto_resume_enabled {
            "额度恢复后继续"
        } else {
            "已关闭"
        },
        RectF::new(
            sw_rect.x + s(74.0),
            sw_rect.y,
            (sw_rect.w - s(134.0)).max(s(40.0)),
            sw_rect.h,
        ),
        s(11.0),
        false,
        if snap.auto_resume_enabled {
            pal.green
        } else {
            pal.text_muted
        },
        TextAlign::Near,
        TextAlign::Center,
    );
    // 绘制 Toggle Switch 轨道与圆形滑块
    let track_w = s(40.0);
    let track_h = s(22.0);
    let track_x = sw_rect.x + sw_rect.w - s(12.0) - track_w;
    let track_y = sw_rect.y + (sw_rect.h - track_h) * 0.5;
    let track_rect = RectF::new(track_x, track_y, track_w, track_h);
    if snap.auto_resume_enabled {
        c.fill_rounded_gradient(
            track_rect,
            track_h * 0.5,
            &[pal.switch_on_a, pal.switch_on_b],
            0.0,
        );
    } else {
        c.draw_rounded_rect(track_rect, track_h * 0.5, Some(pal.switch_off_bg), None);
    }
    let thumb_r = s(8.2);
    let thumb_cx = if snap.auto_resume_enabled {
        track_x + track_w - s(3.0) - thumb_r
    } else {
        track_x + s(3.0) + thumb_r
    };
    let thumb_cy = track_y + track_h * 0.5;
    c.fill_circle(thumb_cx, thumb_cy + 1.0, thumb_r, Color::rgba(0, 0, 0, 48));
    c.fill_circle(thumb_cx, thumb_cy, thumb_r, pal.switch_thumb);
    ctx.buttons.push(HitButton {
        kind: ButtonKind::ToggleAutoResume,
        rect: sw_rect,
        enabled: true,
    });

    // (5) 低强调描边按钮 1：立即尝试恢复（无待恢复任务时严格禁用）
    let retry_rect = RectF::new(ax + col1_w + b_gap_x, row2_y, col2_w, row_h);
    let retry_hover = ctx.hovered == Some(ButtonKind::RetryNow) && retryable;
    let (r_bg, r_border, r_fg) = if !retryable {
        (
            pal.btn_disabled_bg,
            pal.btn_disabled_border,
            pal.btn_disabled_text,
        )
    } else if retry_hover {
        (pal.yellow_bg, pal.yellow, pal.yellow)
    } else {
        (pal.outline_bg, pal.yellow_border, pal.yellow)
    };
    c.draw_rounded_rect(retry_rect, br, Some(r_bg), Some((r_border, 1.0)));
    draw_icon_label_centered(
        c,
        retry_rect,
        VectorIcon::Refresh,
        "立即尝试恢复",
        s(12.0),
        retryable,
        r_fg,
        s(13.0),
        s(6.0),
    );
    ctx.buttons.push(HitButton {
        kind: ButtonKind::RetryNow,
        rect: retry_rect,
        enabled: retryable,
    });

    // (6) 日志操作区域并列按钮：打开日志 + 清除日志（带二次确认）
    let log_slot_x = ax + col1_w + col2_w + b_gap_x * 2.0;
    let log_split_gap = s(6.0);
    let open_log_w = ((col3_w - log_split_gap) * 0.56).round();
    let clear_log_w = (col3_w - log_split_gap - open_log_w).max(s(64.0));

    let log_rect = RectF::new(log_slot_x, row2_y, open_log_w, row_h);
    let log_hover = ctx.hovered == Some(ButtonKind::OpenLog);
    let log_press = ctx.pressed == Some(ButtonKind::OpenLog);
    let log_bg = if log_press {
        pal.outline_pressed
    } else if log_hover {
        pal.outline_hover
    } else {
        pal.outline_bg
    };
    c.draw_rounded_rect(log_rect, br, Some(log_bg), Some((pal.outline_border, 1.0)));
    draw_icon_label_centered(
        c,
        log_rect,
        VectorIcon::LogDoc,
        "打开日志",
        s(11.6),
        false,
        pal.text_secondary,
        s(12.5),
        s(5.0),
    );
    ctx.buttons.push(HitButton {
        kind: ButtonKind::OpenLog,
        rect: log_rect,
        enabled: true,
    });

    let clear_rect = RectF::new(
        log_slot_x + open_log_w + log_split_gap,
        row2_y,
        clear_log_w,
        row_h,
    );
    let clear_hover = ctx.hovered == Some(ButtonKind::ClearLogs);
    let clear_press = ctx.pressed == Some(ButtonKind::ClearLogs);
    let (clr_bg, clr_border, clr_fg) = if clear_press || clear_hover {
        (pal.red_bg, pal.red_border, pal.red)
    } else {
        (pal.outline_bg, pal.outline_border, pal.text_secondary)
    };
    c.draw_rounded_rect(clear_rect, br, Some(clr_bg), Some((clr_border, 1.0)));
    c.draw_text(
        "清除日志",
        clear_rect,
        s(11.6),
        false,
        clr_fg,
        TextAlign::Center,
        TextAlign::Center,
    );
    ctx.buttons.push(HitButton {
        kind: ButtonKind::ClearLogs,
        rect: clear_rect,
        enabled: true,
    });

    y += actions_h + gap;

    // =========================================================================
    // 6. 第五行：最近事件与诊断玻璃卡片（五色语义胶囊）
    // =========================================================================
    let footer_h = s(30.0);
    let events_h = (h - footer_h - s(10.0) - y).max(s(96.0));
    let events_rect = RectF::new(pad, y, content_w, events_h);
    c.draw_glass_card(
        events_rect,
        radius,
        pal.card_bg,
        pal.card_bg_bottom,
        pal.card_border_start,
        pal.card_border_end,
        pal.card_specular,
        pal.card_shadow,
        None,
    );

    c.draw_text(
        "最近事件与诊断",
        RectF::new(pad + s(16.0), y + s(9.0), s(140.0), s(20.0)),
        s(12.5),
        true,
        pal.text_secondary,
        TextAlign::Near,
        TextAlign::Center,
    );

    let (diag_text, diag_style) = if let Some(err) = &snap.last_error {
        (
            format!("异常：{err}"),
            BadgeStyle {
                fg: pal.red,
                bg: pal.red_bg,
                border: pal.red_border,
                dot: Some(pal.red),
                pulse: None,
            },
        )
    } else if let Some(wake) = &snap.last_wake_source {
        (
            format!("最近唤醒：{wake}"),
            BadgeStyle {
                fg: pal.purple,
                bg: pal.purple_bg,
                border: pal.purple_border,
                dot: Some(pal.purple),
                pulse: None,
            },
        )
    } else {
        (
            "运行正常 · 无异常记录".to_string(),
            BadgeStyle {
                fg: pal.green,
                bg: pal.green_bg,
                border: pal.green_border,
                dot: Some(pal.green),
                pulse: None,
            },
        )
    };
    let diag_max = (content_w - s(165.0)).max(s(140.0));
    let diag_est = (c.measure_text_width(&diag_text, s(11.0), false) + s(30.0)).min(diag_max);
    draw_pill(
        c,
        pad + content_w - s(16.0) - diag_est,
        y + s(8.0),
        s(21.0),
        &diag_text,
        s(11.0),
        false,
        diag_style,
        s(8.0),
        s(3.0),
        diag_est,
    );

    c.draw_line(
        pad + s(16.0),
        y + s(34.0),
        pad + content_w - s(16.0),
        y + s(34.0),
        1.0,
        pal.divider,
    );

    let ev_row_h = s(23.0);
    let avail_h = (events_h - s(42.0)).max(ev_row_h);
    let max_rows = ((avail_h / ev_row_h).floor() as usize).clamp(1, 6);
    let mut ey = y + s(38.0);

    for ev in ctx.tracker.items().iter().take(max_rows) {
        let cat_style = event_category_style(&pal, ev.category, ev.level);
        let rx = pad + s(16.0);
        c.fill_circle(rx + s(3.5), ey + ev_row_h * 0.5, s(3.0), cat_style.fg);
        c.draw_text(
            &ev.time_label,
            RectF::new(rx + s(13.0), ey, s(60.0), ev_row_h),
            s(11.0),
            false,
            pal.text_muted,
            TextAlign::Near,
            TextAlign::Center,
        );
        let cat_w = draw_pill(
            c,
            rx + s(76.0),
            ey + s(2.0),
            ev_row_h - s(4.0),
            ev.category,
            s(10.5),
            true,
            cat_style,
            s(7.0),
            0.0,
            s(76.0),
        );
        let msg_x = rx + s(84.0) + cat_w;
        c.draw_text(
            &ev.message,
            RectF::new(
                msg_x,
                ey,
                (pad + content_w - s(16.0) - msg_x).max(s(80.0)),
                ev_row_h,
            ),
            s(11.5),
            false,
            pal.text_primary,
            TextAlign::Near,
            TextAlign::Center,
        );
        ey += ev_row_h;
    }

    // =========================================================================
    // 7. 底部状态栏（Footer）
    // =========================================================================
    let fy = h - footer_h;
    c.fill_rect(RectF::new(0.0, fy, w, footer_h), pal.status_bar_bg);
    c.draw_line(0.0, fy, w, fy, 1.0, pal.divider);

    let (left_text, left_color) = if let Some((fb, lvl)) = &ctx.feedback_text {
        let col = match lvl {
            EventLevel::Success => pal.green,
            EventLevel::Info => pal.blue,
            EventLevel::Warn => pal.yellow,
            EventLevel::Error => pal.red,
        };
        (format!("● {fb}"), col)
    } else {
        let auto_lbl = if autostart::is_enabled() {
            "已启用"
        } else {
            "未启用"
        };
        (
            format!("开机自启动：{auto_lbl}  ·  后台托盘常驻运行"),
            pal.text_muted,
        )
    };
    c.draw_text(
        &left_text,
        RectF::new(pad, fy, content_w * 0.62, footer_h),
        s(11.0),
        false,
        left_color,
        TextAlign::Near,
        TextAlign::Center,
    );
    c.draw_text(
        "关闭窗口将隐藏至托盘  ·  右键托盘退出",
        RectF::new(pad + content_w * 0.62, fy, content_w * 0.38, footer_h),
        s(11.0),
        false,
        pal.text_muted,
        TextAlign::Far,
        TextAlign::Center,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_icon_label_centered(
    c: &Canvas,
    rect: RectF,
    icon: VectorIcon,
    label: &str,
    font_px: f32,
    bold: bool,
    color: Color,
    icon_sz: f32,
    gap: f32,
) {
    let tw = c.measure_text_width(label, font_px, bold);
    let total = (icon_sz + gap + tw).min(rect.w - 10.0);
    let start_x = rect.x + (rect.w - total) * 0.5;
    let cy = rect.y + rect.h * 0.5;
    c.draw_vector_icon(icon, start_x + icon_sz * 0.5, cy, icon_sz, color);
    c.draw_text(
        label,
        RectF::new(
            start_x + icon_sz + gap,
            rect.y,
            (rect.x + rect.w - (start_x + icon_sz + gap) - 4.0).max(8.0),
            rect.h,
        ),
        font_px,
        bold,
        color,
        TextAlign::Near,
        TextAlign::Center,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_brand_agent_card(
    c: &Canvas,
    pal: &Palette,
    tok: &AgentCardTokens,
    rect: RectF,
    name: &str,
    summary: &crate::models::AgentSummary,
    active_title: Option<&str>,
    pulse: f32,
    s: &dyn Fn(f32) -> f32,
    radius: f32,
) {
    let card_state = select_agent_visual_state(summary);
    let is_active = matches!(
        card_state,
        AgentCardVisualState::Active | AgentCardVisualState::FinishingReview
    );

    // 统一浅彩磨砂玻璃体系：空闲与运行平滑衔接，激活态仅适度增强投影、边框、顶条、徽章与数字，绝不整卡变深
    let shadow_col = if is_active {
        tok.active_shadow
    } else {
        tok.idle_shadow
    };
    let shadow_dy = if is_active { s(4.0) } else { s(2.5) };
    c.draw_rounded_rect(
        RectF::new(rect.x, rect.y + shadow_dy, rect.w, rect.h),
        radius,
        Some(shadow_col),
        None,
    );

    let bg_stops = if is_active {
        &tok.active_bg_stops
    } else {
        &tok.idle_bg_stops
    };
    c.fill_rounded_gradient(rect, radius, bg_stops, 24.0);

    let bar_h = if is_active { s(3.0) } else { s(2.0) };
    c.with_rounded_clip(rect, radius, || {
        // 极克制的右上柔和品牌微光
        c.fill_radial_glow(
            rect.x + rect.w * 0.90,
            rect.y + rect.h * 0.14,
            rect.w * 0.42,
            rect.h * 0.68,
            if is_active {
                tok.active_glow
            } else {
                tok.idle_glow
            },
        );
        // 顶部品牌细色条
        c.fill_rect_gradient(
            RectF::new(rect.x, rect.y, rect.w, bar_h),
            &[tok.top_bar, tok.top_bar_end],
            0.0,
        );
        // 顶部 1px 玻璃高光线
        c.draw_line(
            rect.x + radius,
            rect.y + bar_h,
            rect.x + rect.w - radius,
            rect.y + bar_h,
            1.0,
            tok.specular,
        );
    });

    let border_col = match card_state {
        AgentCardVisualState::Active | AgentCardVisualState::FinishingReview => tok.active_border,
        AgentCardVisualState::WaitingQuota => pal.yellow_border,
        AgentCardVisualState::Idle => tok.idle_border,
    };
    let border_w = if is_active { 1.35 } else { 1.0 };
    c.draw_rounded_rect(rect, radius, None, Some((border_col, border_w)));

    let x = rect.x + s(16.0);
    let inner_w = rect.w - s(32.0);

    // 品牌名称 + 状态徽章
    c.draw_text(
        name,
        RectF::new(x, rect.y + s(13.0), s(165.0), s(22.0)),
        s(14.0),
        true,
        tok.title_fg,
        TextAlign::Near,
        TextAlign::Center,
    );

    let st_style = match card_state {
        AgentCardVisualState::Active => BadgeStyle {
            fg: tok.active_pill_fg,
            bg: tok.active_pill_bg,
            border: tok.active_pill_border,
            dot: Some(tok.active_dot),
            pulse: Some(pulse),
        },
        AgentCardVisualState::FinishingReview => BadgeStyle {
            fg: pal.yellow,
            bg: pal.yellow_bg,
            border: pal.yellow_border,
            dot: Some(pal.yellow),
            pulse: Some(pulse),
        },
        AgentCardVisualState::WaitingQuota => BadgeStyle {
            fg: pal.yellow,
            bg: pal.yellow_bg,
            border: pal.yellow_border,
            dot: Some(pal.yellow),
            pulse: Some(pulse),
        },
        AgentCardVisualState::Idle => BadgeStyle {
            fg: tok.idle_pill_fg,
            bg: tok.idle_pill_bg,
            border: tok.idle_pill_border,
            dot: Some(pal.gray),
            pulse: None,
        },
    };
    let est_w = (c.measure_text_width(&summary.state_label, s(11.0), true) + s(30.0))
        .min((inner_w - s(138.0)).max(s(76.0)));
    draw_pill(
        c,
        rect.x + rect.w - s(16.0) - est_w,
        rect.y + s(13.0),
        s(22.0),
        &summary.state_label,
        s(11.0),
        is_active,
        st_style,
        s(8.0),
        s(3.2),
        est_w,
    );

    c.draw_line(
        x,
        rect.y + s(42.0),
        x + inner_w,
        rect.y + s(42.0),
        1.0,
        tok.divider,
    );

    // 指标行 1：有效任务 + Hooks 状态
    let r1_y = rect.y + s(50.0);
    c.draw_text(
        "有效任务：",
        RectF::new(x, r1_y, s(66.0), s(20.0)),
        s(11.5),
        false,
        tok.label_fg,
        TextAlign::Near,
        TextAlign::Center,
    );
    c.draw_text(
        &format!("{} 个", summary.active_task_count),
        RectF::new(x + s(64.0), r1_y - s(1.0), s(60.0), s(22.0)),
        if is_active { s(15.0) } else { s(13.0) },
        true,
        if is_active {
            tok.active_kpi_fg
        } else {
            tok.title_fg
        },
        TextAlign::Near,
        TextAlign::Center,
    );

    let hk_x = x + inner_w * 0.43;
    c.draw_text(
        "Hooks：",
        RectF::new(hk_x, r1_y, s(58.0), s(20.0)),
        s(11.5),
        false,
        tok.label_fg,
        TextAlign::Near,
        TextAlign::Center,
    );
    let hk_style = if summary.hooks_installed {
        BadgeStyle {
            fg: pal.green,
            bg: pal.green_bg,
            border: pal.green_border,
            dot: None,
            pulse: None,
        }
    } else {
        BadgeStyle {
            fg: pal.yellow,
            bg: pal.yellow_bg,
            border: pal.yellow_border,
            dot: None,
            pulse: None,
        }
    };
    draw_pill(
        c,
        hk_x + s(56.0),
        r1_y,
        s(20.0),
        if summary.hooks_installed {
            "已安装"
        } else {
            "未安装"
        },
        s(10.5),
        false,
        hk_style,
        s(7.0),
        0.0,
        (x + inner_w - (hk_x + s(56.0))).max(s(50.0)),
    );

    // 指标行 2：检测来源
    let r2_y = rect.y + s(76.0);
    c.draw_text(
        "检测来源：",
        RectF::new(x, r2_y, s(66.0), s(20.0)),
        s(11.5),
        false,
        tok.label_fg,
        TextAlign::Near,
        TextAlign::Center,
    );
    let src_text = if summary.sources.is_empty() {
        "无".to_string()
    } else {
        summary.sources.join(" · ")
    };
    c.draw_text(
        &src_text,
        RectF::new(x + s(64.0), r2_y, inner_w - s(64.0), s(20.0)),
        s(11.5),
        is_active,
        if is_active {
            tok.accent_fg
        } else {
            tok.muted_fg
        },
        TextAlign::Near,
        TextAlign::Center,
    );

    // 底部当前任务磨砂信息条
    let sub_y = rect.y + s(102.0);
    let sub_rect = RectF::new(x, sub_y, inner_w, s(22.0));
    c.draw_rounded_rect(
        sub_rect,
        s(6.0),
        Some(tok.sub_bg),
        Some((tok.sub_border, 1.0)),
    );
    let sub_text = match active_title {
        Some(t) => format!("当前任务：{t}"),
        None => "当前无执行中的任务".to_string(),
    };
    c.draw_text(
        &sub_text,
        RectF::new(x + s(8.0), sub_y, inner_w - s(16.0), s(22.0)),
        s(11.0),
        is_active,
        if active_title.is_some() {
            tok.sub_active_fg
        } else {
            tok.sub_idle_fg
        },
        TextAlign::Near,
        TextAlign::Center,
    );
}
