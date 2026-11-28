//! 纯 Rust 轻量 GDI+ 抗锯齿矢量双缓冲绘图封装（第二代：支持多段线性渐变、径向弥散光晕、玻璃卡片与线性图标）。
//! 零第三方重型图形库、直接调用 Windows 11 系统自带 `gdiplus.dll`。

use crate::platform_win::wide;
use crate::ui::theme::Color;
use core::ffi::c_void;
use windows_sys::Win32::Graphics::Gdi::HDC;

#[repr(C)]
struct GdiplusStartupInput {
    gdiplus_version: u32,
    debug_event_callback: *const c_void,
    suppress_background_thread: i32,
    suppress_external_codecs: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn inset(self, dx: f32, dy: f32) -> Self {
        Self::new(
            self.x + dx,
            self.y + dy,
            (self.w - dx * 2.0).max(0.0),
            (self.h - dy * 2.0).max(0.0),
        )
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PointF {
    x: f32,
    y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Near,
    Center,
    Far,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorIcon {
    Pause,
    Play,
    Clock,
    ModeSwitch,
    Refresh,
    LogDoc,
    Sun,
    Moon,
}

const SMOOTHING_MODE_ANTI_ALIAS: i32 = 4;
const PIXEL_OFFSET_MODE_HIGH_QUALITY: i32 = 2;
const TEXT_RENDERING_CLEARTYPE_GRID_FIT: i32 = 5;
const UNIT_PIXEL: i32 = 2;
const FONT_STYLE_REGULAR: i32 = 0;
const FONT_STYLE_BOLD: i32 = 1;
const STRING_TRIMMING_ELLIPSIS_CHARACTER: i32 = 3;
const STRING_FORMAT_FLAGS_NO_WRAP: i32 = 0x1000;
const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200A;
const WRAP_MODE_TILE_FLIP_XY: i32 = 3;
const COMBINE_MODE_REPLACE: i32 = 0;
const LINE_CAP_ROUND: i32 = 2;

#[link(name = "gdiplus")]
extern "system" {
    fn GdiplusStartup(
        token: *mut usize,
        input: *const GdiplusStartupInput,
        output: *mut c_void,
    ) -> i32;
    fn GdiplusShutdown(token: usize);

    fn GdipCreateFromHDC(hdc: HDC, graphics: *mut *mut c_void) -> i32;
    fn GdipDeleteGraphics(graphics: *mut c_void) -> i32;
    fn GdipSetSmoothingMode(graphics: *mut c_void, mode: i32) -> i32;
    fn GdipSetPixelOffsetMode(graphics: *mut c_void, mode: i32) -> i32;
    fn GdipSetTextRenderingHint(graphics: *mut c_void, hint: i32) -> i32;

    fn GdipSetClipPath(graphics: *mut c_void, path: *mut c_void, combine_mode: i32) -> i32;
    fn GdipResetClip(graphics: *mut c_void) -> i32;

    fn GdipCreateSolidFill(color: u32, brush: *mut *mut c_void) -> i32;
    fn GdipCreateLineBrushFromRectWithAngle(
        rect: *const RectF,
        color1: u32,
        color2: u32,
        angle: f32,
        is_angle_scalable: i32,
        wrap_mode: i32,
        line_gradient: *mut *mut c_void,
    ) -> i32;
    fn GdipSetLinePresetBlend(
        brush: *mut c_void,
        blend: *const u32,
        positions: *const f32,
        count: i32,
    ) -> i32;
    fn GdipCreatePathGradientFromPath(path: *const c_void, poly_gradient: *mut *mut c_void) -> i32;
    fn GdipSetPathGradientCenterColor(brush: *mut c_void, colors: u32) -> i32;
    fn GdipSetPathGradientSurroundColorsWithCount(
        brush: *mut c_void,
        colors: *const u32,
        count: *mut i32,
    ) -> i32;
    fn GdipSetPathGradientCenterPoint(brush: *mut c_void, points: *const PointF) -> i32;
    fn GdipDeleteBrush(brush: *mut c_void) -> i32;

    fn GdipCreatePen1(color: u32, width: f32, unit: i32, pen: *mut *mut c_void) -> i32;
    fn GdipCreatePen2(brush: *mut c_void, width: f32, unit: i32, pen: *mut *mut c_void) -> i32;
    fn GdipSetPenLineCap197819(
        pen: *mut c_void,
        start_cap: i32,
        end_cap: i32,
        dash_cap: i32,
    ) -> i32;
    fn GdipDeletePen(pen: *mut c_void) -> i32;

    fn GdipCreatePath(fill_mode: i32, path: *mut *mut c_void) -> i32;
    fn GdipDeletePath(path: *mut c_void) -> i32;
    fn GdipAddPathArc(
        path: *mut c_void,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        start_angle: f32,
        sweep_angle: f32,
    ) -> i32;
    fn GdipAddPathEllipse(path: *mut c_void, x: f32, y: f32, width: f32, height: f32) -> i32;
    fn GdipClosePathFigure(path: *mut c_void) -> i32;

    fn GdipFillPath(graphics: *mut c_void, brush: *mut c_void, path: *mut c_void) -> i32;
    fn GdipDrawPath(graphics: *mut c_void, pen: *mut c_void, path: *mut c_void) -> i32;
    fn GdipFillRectangle(
        graphics: *mut c_void,
        brush: *mut c_void,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) -> i32;
    fn GdipFillEllipse(
        graphics: *mut c_void,
        brush: *mut c_void,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) -> i32;
    fn GdipDrawEllipse(
        graphics: *mut c_void,
        pen: *mut c_void,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) -> i32;
    fn GdipDrawArc(
        graphics: *mut c_void,
        pen: *mut c_void,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        start_angle: f32,
        sweep_angle: f32,
    ) -> i32;
    fn GdipDrawLine(
        graphics: *mut c_void,
        pen: *mut c_void,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    ) -> i32;

    fn GdipCreateFontFamilyFromName(
        name: *const u16,
        collection: *mut c_void,
        family: *mut *mut c_void,
    ) -> i32;
    fn GdipDeleteFontFamily(family: *mut c_void) -> i32;
    fn GdipCreateFont(
        family: *mut c_void,
        em_size: f32,
        style: i32,
        unit: i32,
        font: *mut *mut c_void,
    ) -> i32;
    fn GdipDeleteFont(font: *mut c_void) -> i32;

    fn GdipCreateStringFormat(
        format_attributes: i32,
        language: u16,
        format: *mut *mut c_void,
    ) -> i32;
    fn GdipDeleteStringFormat(format: *mut c_void) -> i32;
    fn GdipSetStringFormatAlign(format: *mut c_void, align: i32) -> i32;
    fn GdipSetStringFormatLineAlign(format: *mut c_void, align: i32) -> i32;
    fn GdipSetStringFormatTrimming(format: *mut c_void, trimming: i32) -> i32;
    fn GdipSetStringFormatFlags(format: *mut c_void, flags: i32) -> i32;

    fn GdipDrawString(
        graphics: *mut c_void,
        string: *const u16,
        length: i32,
        font: *const c_void,
        layout_rect: *const RectF,
        format: *const c_void,
        brush: *const c_void,
    ) -> i32;
    fn GdipMeasureString(
        graphics: *mut c_void,
        string: *const u16,
        length: i32,
        font: *const c_void,
        layout_rect: *const RectF,
        format: *const c_void,
        bounding_box: *mut RectF,
        codepoints_fitted: *mut i32,
        lines_filled: *mut i32,
    ) -> i32;

    fn GdipCreateBitmapFromScan0(
        width: i32,
        height: i32,
        stride: i32,
        format: i32,
        scan0: *mut u8,
        bitmap: *mut *mut c_void,
    ) -> i32;
    fn GdipDrawImageRectI(
        graphics: *mut c_void,
        image: *mut c_void,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> i32;
    fn GdipDisposeImage(image: *mut c_void) -> i32;
}

/// RAII GDI+ 运行时守护。
pub struct GdiPlusRuntime {
    token: usize,
    active: bool,
}

impl GdiPlusRuntime {
    pub fn start() -> Self {
        let mut token = 0usize;
        let input = GdiplusStartupInput {
            gdiplus_version: 1,
            debug_event_callback: std::ptr::null(),
            suppress_background_thread: 0,
            suppress_external_codecs: 0,
        };
        let status = unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) };
        Self {
            token,
            active: status == 0,
        }
    }
}

impl Drop for GdiPlusRuntime {
    fn drop(&mut self) {
        if self.active {
            unsafe { GdiplusShutdown(self.token) };
        }
    }
}

/// 预转换的 32bpp BGRA 品牌图标缓存。
pub struct CachedBitmap {
    _bgra: Vec<u8>,
    bmp: *mut c_void,
}

impl CachedBitmap {
    pub fn from_rgba(width: i32, height: i32, rgba: &[u8]) -> Option<Self> {
        let expected = (width * height * 4) as usize;
        if rgba.len() != expected {
            return None;
        }
        let mut bgra = vec![0u8; expected];
        for i in (0..expected).step_by(4) {
            bgra[i] = rgba[i + 2];
            bgra[i + 1] = rgba[i + 1];
            bgra[i + 2] = rgba[i];
            bgra[i + 3] = rgba[i + 3];
        }
        let mut bmp: *mut c_void = std::ptr::null_mut();
        let st = unsafe {
            GdipCreateBitmapFromScan0(
                width,
                height,
                width * 4,
                PIXEL_FORMAT_32BPP_ARGB,
                bgra.as_mut_ptr(),
                &mut bmp,
            )
        };
        if st == 0 && !bmp.is_null() {
            Some(Self { _bgra: bgra, bmp })
        } else {
            None
        }
    }
}

impl Drop for CachedBitmap {
    fn drop(&mut self) {
        if !self.bmp.is_null() {
            unsafe {
                GdipDisposeImage(self.bmp);
            }
        }
    }
}

unsafe fn make_rounded_path(rect: RectF, radius: f32) -> *mut c_void {
    let mut path: *mut c_void = std::ptr::null_mut();
    if rect.w <= 1.0 || rect.h <= 1.0 {
        return path;
    }
    let r = radius.min(rect.w * 0.5).min(rect.h * 0.5).max(1.0);
    let d = r * 2.0;
    if GdipCreatePath(0, &mut path) != 0 || path.is_null() {
        return std::ptr::null_mut();
    }
    GdipAddPathArc(path, rect.x, rect.y, d, d, 180.0, 90.0);
    GdipAddPathArc(path, rect.x + rect.w - d, rect.y, d, d, 270.0, 90.0);
    GdipAddPathArc(
        path,
        rect.x + rect.w - d,
        rect.y + rect.h - d,
        d,
        d,
        0.0,
        90.0,
    );
    GdipAddPathArc(path, rect.x, rect.y + rect.h - d, d, d, 90.0, 90.0);
    GdipClosePathFigure(path);
    path
}

/// 绑定到内存离屏 DC 的抗锯齿矢量绘图上下文。
pub struct Canvas {
    g: *mut c_void,
    family: *mut c_void,
}

impl Canvas {
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn from_hdc(hdc: HDC) -> Option<Self> {
        let mut g: *mut c_void = std::ptr::null_mut();
        unsafe {
            if GdipCreateFromHDC(hdc, &mut g) != 0 || g.is_null() {
                return None;
            }
            GdipSetSmoothingMode(g, SMOOTHING_MODE_ANTI_ALIAS);
            GdipSetPixelOffsetMode(g, PIXEL_OFFSET_MODE_HIGH_QUALITY);
            GdipSetTextRenderingHint(g, TEXT_RENDERING_CLEARTYPE_GRID_FIT);

            let mut family: *mut c_void = std::ptr::null_mut();
            let primary = wide("Microsoft YaHei UI");
            if GdipCreateFontFamilyFromName(primary.as_ptr(), std::ptr::null_mut(), &mut family)
                != 0
                || family.is_null()
            {
                let fallback = wide("Segoe UI");
                let _ = GdipCreateFontFamilyFromName(
                    fallback.as_ptr(),
                    std::ptr::null_mut(),
                    &mut family,
                );
            }
            Some(Self { g, family })
        }
    }

    pub fn fill_rect(&self, rect: RectF, color: Color) {
        unsafe {
            let mut brush: *mut c_void = std::ptr::null_mut();
            if GdipCreateSolidFill(color.0, &mut brush) == 0 && !brush.is_null() {
                GdipFillRectangle(self.g, brush, rect.x, rect.y, rect.w, rect.h);
                GdipDeleteBrush(brush);
            }
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, color: Color) {
        unsafe {
            let mut brush: *mut c_void = std::ptr::null_mut();
            if GdipCreateSolidFill(color.0, &mut brush) == 0 && !brush.is_null() {
                GdipFillEllipse(self.g, brush, cx - r, cy - r, r * 2.0, r * 2.0);
                GdipDeleteBrush(brush);
            }
        }
    }

    /// 绘制平滑径向弥散光晕（用于氛围背景、卡片右上角微光与状态点呼吸光晕）。
    pub fn fill_radial_glow(&self, cx: f32, cy: f32, rx: f32, ry: f32, center_color: Color) {
        if rx <= 1.0 || ry <= 1.0 || (center_color.0 >> 24) == 0 {
            return;
        }
        unsafe {
            let mut path: *mut c_void = std::ptr::null_mut();
            if GdipCreatePath(0, &mut path) != 0 || path.is_null() {
                return;
            }
            GdipAddPathEllipse(path, cx - rx, cy - ry, rx * 2.0, ry * 2.0);
            let mut brush: *mut c_void = std::ptr::null_mut();
            if GdipCreatePathGradientFromPath(path, &mut brush) == 0 && !brush.is_null() {
                let pt = PointF { x: cx, y: cy };
                GdipSetPathGradientCenterPoint(brush, &pt);
                GdipSetPathGradientCenterColor(brush, center_color.0);
                let surround = center_color.with_alpha(0).0;
                let mut count = 1i32;
                GdipSetPathGradientSurroundColorsWithCount(brush, &surround, &mut count);
                GdipFillPath(self.g, brush, path);
                GdipDeleteBrush(brush);
            }
            GdipDeletePath(path);
        }
    }

    pub fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: Color) {
        unsafe {
            let mut pen: *mut c_void = std::ptr::null_mut();
            if GdipCreatePen1(color.0, width, UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
                GdipDrawLine(self.g, pen, x1, y1, x2, y2);
                GdipDeletePen(pen);
            }
        }
    }

    /// 设置圆角矩形裁剪区（在 closure 内绘制顶部装饰条/径向微光，严丝合缝贴合圆角）。
    pub fn with_rounded_clip<F: FnOnce()>(&self, rect: RectF, radius: f32, f: F) {
        unsafe {
            let path = make_rounded_path(rect, radius);
            if !path.is_null() {
                GdipSetClipPath(self.g, path, COMBINE_MODE_REPLACE);
                f();
                GdipResetClip(self.g);
                GdipDeletePath(path);
            } else {
                f();
            }
        }
    }

    pub fn draw_rounded_rect(
        &self,
        rect: RectF,
        radius: f32,
        fill: Option<Color>,
        stroke: Option<(Color, f32)>,
    ) {
        unsafe {
            let path = make_rounded_path(rect, radius);
            if path.is_null() {
                return;
            }
            if let Some(bg) = fill {
                let mut brush: *mut c_void = std::ptr::null_mut();
                if GdipCreateSolidFill(bg.0, &mut brush) == 0 && !brush.is_null() {
                    GdipFillPath(self.g, brush, path);
                    GdipDeleteBrush(brush);
                }
            }
            if let Some((border, width)) = stroke {
                let mut pen: *mut c_void = std::ptr::null_mut();
                if GdipCreatePen1(border.0, width, UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
                    GdipDrawPath(self.g, pen, path);
                    GdipDeletePen(pen);
                }
            }
            GdipDeletePath(path);
        }
    }

    /// 多色线性渐变填充圆角矩形（2 色或 3 色，任意角度）。
    pub fn fill_rounded_gradient(&self, rect: RectF, radius: f32, stops: &[Color], angle_deg: f32) {
        if stops.len() < 2 || rect.w <= 1.0 || rect.h <= 1.0 {
            return;
        }
        unsafe {
            let path = make_rounded_path(rect, radius);
            if path.is_null() {
                return;
            }
            let grad_rect = RectF::new(rect.x - 1.0, rect.y - 1.0, rect.w + 2.0, rect.h + 2.0);
            let mut brush: *mut c_void = std::ptr::null_mut();
            if GdipCreateLineBrushFromRectWithAngle(
                &grad_rect,
                stops[0].0,
                stops[stops.len() - 1].0,
                angle_deg,
                0,
                WRAP_MODE_TILE_FLIP_XY,
                &mut brush,
            ) == 0
                && !brush.is_null()
            {
                if stops.len() == 3 {
                    let colors = [stops[0].0, stops[1].0, stops[2].0];
                    let pos = [0.0f32, 0.5f32, 1.0f32];
                    GdipSetLinePresetBlend(brush, colors.as_ptr(), pos.as_ptr(), 3);
                }
                GdipFillPath(self.g, brush, path);
                GdipDeleteBrush(brush);
            }
            GdipDeletePath(path);
        }
    }

    /// 用线性渐变填充普通矩形（常用于卡片内裁剪后的顶部 3px 品牌渐变装饰条）。
    pub fn fill_rect_gradient(&self, rect: RectF, stops: &[Color], angle_deg: f32) {
        if stops.len() < 2 || rect.w <= 0.5 || rect.h <= 0.5 {
            return;
        }
        unsafe {
            let grad_rect = RectF::new(rect.x - 1.0, rect.y - 1.0, rect.w + 2.0, rect.h + 2.0);
            let mut brush: *mut c_void = std::ptr::null_mut();
            if GdipCreateLineBrushFromRectWithAngle(
                &grad_rect,
                stops[0].0,
                stops[stops.len() - 1].0,
                angle_deg,
                0,
                WRAP_MODE_TILE_FLIP_XY,
                &mut brush,
            ) == 0
                && !brush.is_null()
            {
                if stops.len() == 3 {
                    let colors = [stops[0].0, stops[1].0, stops[2].0];
                    let pos = [0.0f32, 0.5f32, 1.0f32];
                    GdipSetLinePresetBlend(brush, colors.as_ptr(), pos.as_ptr(), 3);
                }
                GdipFillRectangle(self.g, brush, rect.x, rect.y, rect.w, rect.h);
                GdipDeleteBrush(brush);
            }
        }
    }

    /// 线性渐变描边圆角矩形（用于深色模式青紫细边与高光边框）。
    pub fn stroke_rounded_gradient(
        &self,
        rect: RectF,
        radius: f32,
        color_a: Color,
        color_b: Color,
        width: f32,
        angle_deg: f32,
    ) {
        if rect.w <= 1.0 || rect.h <= 1.0 {
            return;
        }
        unsafe {
            let path = make_rounded_path(rect, radius);
            if path.is_null() {
                return;
            }
            let grad_rect = RectF::new(rect.x - 1.0, rect.y - 1.0, rect.w + 2.0, rect.h + 2.0);
            let mut brush: *mut c_void = std::ptr::null_mut();
            if GdipCreateLineBrushFromRectWithAngle(
                &grad_rect,
                color_a.0,
                color_b.0,
                angle_deg,
                0,
                WRAP_MODE_TILE_FLIP_XY,
                &mut brush,
            ) == 0
                && !brush.is_null()
            {
                let mut pen: *mut c_void = std::ptr::null_mut();
                if GdipCreatePen2(brush, width, UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
                    GdipDrawPath(self.g, pen, path);
                    GdipDeletePen(pen);
                }
                GdipDeleteBrush(brush);
            }
            GdipDeletePath(path);
        }
    }

    /// 绘制轻量化玻璃感卡片（柔和投影 + 半透明双色表面 + 渐变细边 + 顶部 1px 高光线）。
    #[allow(clippy::too_many_arguments)]
    pub fn draw_glass_card(
        &self,
        rect: RectF,
        radius: f32,
        bg_top: Color,
        bg_bottom: Color,
        border_a: Color,
        border_b: Color,
        specular: Color,
        shadow: Color,
        outer_glow: Option<Color>,
    ) {
        // 1. 激活态可选外框柔和发光
        if let Some(glow) = outer_glow {
            self.draw_rounded_rect(
                rect.inset(-2.0, -2.0),
                radius + 2.0,
                None,
                Some((glow, 3.0)),
            );
        }
        // 2. 轻量底部投影
        let shadow_rect = RectF::new(rect.x, rect.y + 3.0, rect.w, rect.h);
        self.draw_rounded_rect(shadow_rect, radius, Some(shadow), None);

        // 3. 半透明微渐变玻璃主体
        self.fill_rounded_gradient(rect, radius, &[bg_top, bg_bottom], 90.0);

        // 4. 顶部 1px 柔和高光线
        self.draw_line(
            rect.x + radius,
            rect.y + 1.0,
            rect.x + rect.w - radius,
            rect.y + 1.0,
            1.0,
            specular,
        );

        // 5. 细渐变边框
        self.stroke_rounded_gradient(rect, radius, border_a, border_b, 1.0, 25.0);
    }

    /// 呼吸灯状态点（含柔和外圈光晕；`pulse` ∈ [0.0, 1.0]，静态点传 None）。
    pub fn draw_status_dot(&self, cx: f32, cy: f32, r: f32, color: Color, pulse: Option<f32>) {
        if let Some(p) = pulse {
            let glow_r = r * (2.15 + 0.75 * p);
            let alpha = (42.0 + 52.0 * p).round().clamp(20.0, 110.0) as u8;
            self.fill_radial_glow(cx, cy, glow_r, glow_r, color.with_alpha(alpha));
        }
        self.fill_circle(cx, cy, r, color);
    }

    /// 统一风格的简洁线性矢量图标（1.5px 圆头描边，服务于按钮辅助识别）。
    pub fn draw_vector_icon(&self, icon: VectorIcon, cx: f32, cy: f32, size: f32, color: Color) {
        let half = size * 0.5;
        let stroke = (size * 0.115).clamp(1.25, 2.0);
        unsafe {
            let mut pen: *mut c_void = std::ptr::null_mut();
            if GdipCreatePen1(color.0, stroke, UNIT_PIXEL, &mut pen) != 0 || pen.is_null() {
                return;
            }
            GdipSetPenLineCap197819(pen, LINE_CAP_ROUND, LINE_CAP_ROUND, 0);
            match icon {
                VectorIcon::Pause => {
                    let dx = size * 0.19;
                    let h = size * 0.36;
                    GdipDrawLine(self.g, pen, cx - dx, cy - h, cx - dx, cy + h);
                    GdipDrawLine(self.g, pen, cx + dx, cy - h, cx + dx, cy + h);
                }
                VectorIcon::Play => {
                    let l = cx - size * 0.22;
                    let r = cx + size * 0.30;
                    let h = size * 0.36;
                    GdipDrawLine(self.g, pen, l, cy - h, r, cy);
                    GdipDrawLine(self.g, pen, r, cy, l, cy + h);
                    GdipDrawLine(self.g, pen, l, cy + h, l, cy - h);
                }
                VectorIcon::Clock => {
                    let d = size * 0.84;
                    GdipDrawEllipse(self.g, pen, cx - d * 0.5, cy - d * 0.5, d, d);
                    GdipDrawLine(self.g, pen, cx, cy, cx, cy - size * 0.24);
                    GdipDrawLine(self.g, pen, cx, cy, cx + size * 0.20, cy + size * 0.10);
                }
                VectorIcon::ModeSwitch => {
                    let w = size * 0.38;
                    let dy = size * 0.20;
                    // 上向右箭头
                    GdipDrawLine(self.g, pen, cx - w, cy - dy, cx + w, cy - dy);
                    GdipDrawLine(
                        self.g,
                        pen,
                        cx + w - size * 0.16,
                        cy - dy - size * 0.14,
                        cx + w,
                        cy - dy,
                    );
                    // 下向左箭头
                    GdipDrawLine(self.g, pen, cx + w, cy + dy, cx - w, cy + dy);
                    GdipDrawLine(
                        self.g,
                        pen,
                        cx - w + size * 0.16,
                        cy + dy + size * 0.14,
                        cx - w,
                        cy + dy,
                    );
                }
                VectorIcon::Refresh => {
                    let d = size * 0.80;
                    GdipDrawArc(self.g, pen, cx - d * 0.5, cy - d * 0.5, d, d, -55.0, 295.0);
                    let ax = cx + d * 0.30;
                    let ay = cy - d * 0.34;
                    GdipDrawLine(self.g, pen, ax, ay, ax - size * 0.20, ay - size * 0.04);
                    GdipDrawLine(self.g, pen, ax, ay, ax + size * 0.04, ay - size * 0.20);
                }
                VectorIcon::LogDoc => {
                    let rw = size * 0.68;
                    let rh = size * 0.82;
                    let left = cx - rw * 0.5;
                    let top = cy - rh * 0.5;
                    GdipDrawLine(self.g, pen, left, top, left + rw, top);
                    GdipDrawLine(self.g, pen, left + rw, top, left + rw, top + rh);
                    GdipDrawLine(self.g, pen, left + rw, top + rh, left, top + rh);
                    GdipDrawLine(self.g, pen, left, top + rh, left, top);
                    GdipDrawLine(
                        self.g,
                        pen,
                        left + size * 0.15,
                        cy - size * 0.12,
                        left + rw - size * 0.15,
                        cy - size * 0.12,
                    );
                    GdipDrawLine(
                        self.g,
                        pen,
                        left + size * 0.15,
                        cy + size * 0.14,
                        left + rw - size * 0.22,
                        cy + size * 0.14,
                    );
                }
                VectorIcon::Sun => {
                    let cd = size * 0.44;
                    GdipDrawEllipse(self.g, pen, cx - cd * 0.5, cy - cd * 0.5, cd, cd);
                    for deg in [0.0f32, 90.0, 180.0, 270.0, 45.0, 135.0, 225.0, 315.0] {
                        let rad = deg.to_radians();
                        let r1 = size * 0.34;
                        let r2 = half;
                        GdipDrawLine(
                            self.g,
                            pen,
                            cx + rad.cos() * r1,
                            cy + rad.sin() * r1,
                            cx + rad.cos() * r2,
                            cy + rad.sin() * r2,
                        );
                    }
                }
                VectorIcon::Moon => {
                    let d = size * 0.78;
                    GdipDrawArc(self.g, pen, cx - d * 0.5, cy - d * 0.5, d, d, 30.0, 260.0);
                    GdipDrawArc(
                        self.g,
                        pen,
                        cx - d * 0.22,
                        cy - d * 0.44,
                        d * 0.62,
                        d * 0.62,
                        105.0,
                        155.0,
                    );
                }
            }
            GdipDeletePen(pen);
        }
    }

    pub fn draw_bitmap(&self, bmp: &CachedBitmap, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            GdipDrawImageRectI(self.g, bmp.bmp, x, y, w, h);
        }
    }

    /// 绘制单行抗锯齿 ClearType 文本（超长自动省略号，绝不溢出卡片）。
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &self,
        text: &str,
        rect: RectF,
        px_size: f32,
        bold: bool,
        color: Color,
        h_align: TextAlign,
        v_align: TextAlign,
    ) {
        if text.is_empty() || self.family.is_null() || rect.w <= 2.0 || rect.h <= 2.0 {
            return;
        }
        let wtext: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let mut font: *mut c_void = std::ptr::null_mut();
            let style = if bold {
                FONT_STYLE_BOLD
            } else {
                FONT_STYLE_REGULAR
            };
            if GdipCreateFont(self.family, px_size, style, UNIT_PIXEL, &mut font) != 0
                || font.is_null()
            {
                return;
            }
            let mut fmt: *mut c_void = std::ptr::null_mut();
            let mut brush: *mut c_void = std::ptr::null_mut();
            if GdipCreateStringFormat(0, 0, &mut fmt) == 0
                && !fmt.is_null()
                && GdipCreateSolidFill(color.0, &mut brush) == 0
                && !brush.is_null()
            {
                GdipSetStringFormatAlign(
                    fmt,
                    match h_align {
                        TextAlign::Near => 0,
                        TextAlign::Center => 1,
                        TextAlign::Far => 2,
                    },
                );
                GdipSetStringFormatLineAlign(
                    fmt,
                    match v_align {
                        TextAlign::Near => 0,
                        TextAlign::Center => 1,
                        TextAlign::Far => 2,
                    },
                );
                GdipSetStringFormatFlags(fmt, STRING_FORMAT_FLAGS_NO_WRAP);
                GdipSetStringFormatTrimming(fmt, STRING_TRIMMING_ELLIPSIS_CHARACTER);
                GdipDrawString(
                    self.g,
                    wtext.as_ptr(),
                    wtext.len() as i32,
                    font,
                    &rect,
                    fmt,
                    brush,
                );
            }
            if !brush.is_null() {
                GdipDeleteBrush(brush);
            }
            if !fmt.is_null() {
                GdipDeleteStringFormat(fmt);
            }
            GdipDeleteFont(font);
        }
    }

    /// 精确测量单行文本像素宽度。
    pub fn measure_text_width(&self, text: &str, px_size: f32, bold: bool) -> f32 {
        if text.is_empty() || self.family.is_null() {
            return 0.0;
        }
        let wtext: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let mut font: *mut c_void = std::ptr::null_mut();
            let style = if bold {
                FONT_STYLE_BOLD
            } else {
                FONT_STYLE_REGULAR
            };
            if GdipCreateFont(self.family, px_size, style, UNIT_PIXEL, &mut font) != 0
                || font.is_null()
            {
                return 0.0;
            }
            let mut fmt: *mut c_void = std::ptr::null_mut();
            let mut out = RectF::new(0.0, 0.0, 0.0, 0.0);
            let layout = RectF::new(0.0, 0.0, 2000.0, px_size * 2.0);
            if GdipCreateStringFormat(0, 0, &mut fmt) == 0 && !fmt.is_null() {
                GdipSetStringFormatFlags(fmt, STRING_FORMAT_FLAGS_NO_WRAP);
                let mut fitted = 0i32;
                let mut lines = 0i32;
                GdipMeasureString(
                    self.g,
                    wtext.as_ptr(),
                    wtext.len() as i32,
                    font,
                    &layout,
                    fmt,
                    &mut out,
                    &mut fitted,
                    &mut lines,
                );
                GdipDeleteStringFormat(fmt);
            }
            GdipDeleteFont(font);
            out.w.ceil()
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            if !self.family.is_null() {
                GdipDeleteFontFamily(self.family);
            }
            if !self.g.is_null() {
                GdipDeleteGraphics(self.g);
            }
        }
    }
}
