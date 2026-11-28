//! Windows 11 Fluent 风格主题系统（第四轮精修：深主浅次视觉层级）。
//! 层级秩序：
//! - 第一层（主视觉）：顶部系统总览 Hero Card 保持深色强状态主横幅；
//! - 第二层（次级强调）：Codex（浅薄荷青→冰蓝）与 Antigravity（浅薰衣草→淡粉紫）统一为浅彩磨砂玻璃卡片，
//!   激活态通过顶部细色条、状态徽章、呼吸点、数字与柔影边框增强，绝不整卡变深与 Hero 撞层；
//! - 第三层（功能操作）：下方额度恢复、快捷操作、最近事件保持清爽柔和，自然衔接。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeKind {
    Dark,
    Light,
}

impl ThemeKind {
    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Dark => "深色主题",
            Self::Light => "浅色主题",
        }
    }
}

/// ARGB 颜色（`0xAARRGGBB`，与 GDI+ 原生格式一致）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color(pub u32);

impl Color {
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self(((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 255)
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self((self.0 & 0x00FF_FFFF) | ((a as u32) << 24))
    }

    pub const fn to_rgb_tuple(self) -> (u8, u8, u8) {
        (
            ((self.0 >> 16) & 0xFF) as u8,
            ((self.0 >> 8) & 0xFF) as u8,
            (self.0 & 0xFF) as u8,
        )
    }
}

/// 顶部 Hero Card 状态枚举。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeroVisualState {
    Idle,
    Active,
    TemporaryHold,
    RecoveryPending,
    Paused,
    Error,
}

/// Agent 卡片状态枚举。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentCardVisualState {
    Idle,
    Active,
    FinishingReview,
    WaitingQuota,
}

/// 顶部 Hero Card 配色令牌（始终作为页面第一层深色主横幅）。
#[derive(Clone, Copy, Debug)]
pub struct HeroTheme {
    pub stops: [Color; 3],
    pub glow_tr: Color,
    pub border: Color,
    pub specular: Color,
    pub shadow: Color,
    pub scrim: Color,
    pub dot: Color,
    pub kicker_fg: Color,
    pub headline_fg: Color,
    pub sub_fg: Color,
    pub meta_fg: Color,
    pub tile_bg: Color,
    pub tile_border: Color,
    pub tile_label_fg: Color,
    pub tile_val_fg: Color,
    pub tile_kpi_fg: Color,
    pub tile_sub_fg: Color,
}

impl HeroTheme {
    pub const fn for_state(theme: ThemeKind, state: HeroVisualState) -> Self {
        match state {
            // 空闲待机：沉稳深石板蓝紫主横幅，与下方浅彩玻璃卡片拉开清晰“深主浅次”层级
            HeroVisualState::Idle => Self {
                stops: [
                    Color::rgb(30, 41, 59), // #1E293B
                    Color::rgb(43, 55, 88), // #2B3758
                    Color::rgb(30, 58, 95), // #1E3A5F
                ],
                glow_tr: Color::rgba(129, 140, 248, 56),
                border: Color::rgba(148, 163, 184, 96),
                specular: Color::rgba(255, 255, 255, 58),
                shadow: match theme {
                    ThemeKind::Dark => Color::rgba(2, 6, 18, 110),
                    ThemeKind::Light => Color::rgba(15, 23, 42, 42),
                },
                scrim: Color::rgba(8, 14, 28, 42),
                dot: Color::rgb(148, 163, 184),
                kicker_fg: Color::rgba(203, 213, 225, 220),
                headline_fg: Color::rgb(255, 255, 255),
                sub_fg: Color::rgba(226, 232, 240, 230),
                meta_fg: Color::rgba(186, 200, 220, 192),
                tile_bg: Color::rgba(11, 18, 34, 92),
                tile_border: Color::rgba(148, 163, 184, 58),
                tile_label_fg: Color::rgba(196, 210, 228, 205),
                tile_val_fg: Color::rgb(248, 250, 252),
                tile_kpi_fg: Color::rgb(226, 232, 240),
                tile_sub_fg: Color::rgba(186, 200, 220, 178),
            },
            // 运行中 / 防睡眠生效中：深邃高饱和极光青绿主横幅
            HeroVisualState::Active => Self {
                stops: [
                    Color::rgb(3, 105, 161),  // #0369A1
                    Color::rgb(15, 118, 110), // #0F766E
                    Color::rgb(5, 150, 105),  // #059669
                ],
                glow_tr: Color::rgba(94, 234, 212, 92),
                border: Color::rgba(94, 234, 212, 132),
                specular: Color::rgba(255, 255, 255, 76),
                shadow: match theme {
                    ThemeKind::Dark => Color::rgba(2, 20, 28, 128),
                    ThemeKind::Light => Color::rgba(3, 105, 161, 48),
                },
                scrim: Color::rgba(4, 20, 30, 68),
                dot: Color::rgb(110, 231, 183),
                kicker_fg: Color::rgba(224, 247, 250, 225),
                headline_fg: Color::rgb(255, 255, 255),
                sub_fg: Color::rgba(241, 248, 252, 236),
                meta_fg: Color::rgba(209, 238, 244, 196),
                tile_bg: Color::rgba(5, 16, 26, 98),
                tile_border: Color::rgba(153, 246, 228, 56),
                tile_label_fg: Color::rgba(204, 238, 242, 208),
                tile_val_fg: Color::rgb(255, 255, 255),
                tile_kpi_fg: Color::rgb(153, 246, 228),
                tile_sub_fg: Color::rgba(204, 238, 242, 180),
            },
            // 临时保持唤醒：琥珀橙 → 玫粉高提醒感
            HeroVisualState::TemporaryHold => Self {
                stops: [
                    Color::rgb(234, 88, 12), // #EA580C
                    Color::rgb(225, 64, 72),
                    Color::rgb(219, 39, 119), // #DB2777
                ],
                glow_tr: Color::rgba(253, 186, 116, 86),
                border: Color::rgba(253, 186, 116, 128),
                specular: Color::rgba(255, 255, 255, 72),
                shadow: match theme {
                    ThemeKind::Dark => Color::rgba(28, 8, 16, 124),
                    ThemeKind::Light => Color::rgba(219, 39, 119, 44),
                },
                scrim: Color::rgba(28, 10, 18, 72),
                dot: Color::rgb(253, 224, 71),
                kicker_fg: Color::rgba(255, 241, 235, 225),
                headline_fg: Color::rgb(255, 255, 255),
                sub_fg: Color::rgba(255, 245, 240, 238),
                meta_fg: Color::rgba(254, 226, 218, 196),
                tile_bg: Color::rgba(24, 8, 16, 96),
                tile_border: Color::rgba(254, 215, 170, 56),
                tile_label_fg: Color::rgba(254, 226, 218, 210),
                tile_val_fg: Color::rgb(255, 255, 255),
                tile_kpi_fg: Color::rgb(254, 240, 138),
                tile_sub_fg: Color::rgba(254, 226, 218, 182),
            },
            // 额度暂停等待恢复：暖琥珀金主横幅
            HeroVisualState::RecoveryPending => Self {
                stops: [
                    Color::rgb(120, 53, 15),
                    Color::rgb(161, 74, 12),
                    Color::rgb(180, 83, 9),
                ],
                glow_tr: Color::rgba(251, 191, 36, 82),
                border: Color::rgba(251, 191, 36, 122),
                specular: Color::rgba(255, 255, 255, 62),
                shadow: match theme {
                    ThemeKind::Dark => Color::rgba(20, 10, 4, 116),
                    ThemeKind::Light => Color::rgba(180, 83, 9, 40),
                },
                scrim: Color::rgba(20, 12, 4, 62),
                dot: Color::rgb(253, 224, 71),
                kicker_fg: Color::rgba(254, 243, 199, 225),
                headline_fg: Color::rgb(255, 255, 255),
                sub_fg: Color::rgba(255, 248, 228, 235),
                meta_fg: Color::rgba(253, 230, 138, 196),
                tile_bg: Color::rgba(24, 14, 4, 92),
                tile_border: Color::rgba(253, 230, 138, 54),
                tile_label_fg: Color::rgba(254, 243, 199, 210),
                tile_val_fg: Color::rgb(255, 255, 255),
                tile_kpi_fg: Color::rgb(253, 224, 71),
                tile_sub_fg: Color::rgba(254, 243, 199, 180),
            },
            HeroVisualState::Paused => Self {
                stops: [
                    Color::rgb(45, 45, 62),
                    Color::rgb(88, 62, 28),
                    Color::rgb(112, 58, 18),
                ],
                glow_tr: Color::rgba(251, 191, 36, 62),
                border: Color::rgba(251, 191, 36, 108),
                specular: Color::rgba(255, 255, 255, 56),
                shadow: Color::rgba(10, 10, 18, 96),
                scrim: Color::rgba(12, 12, 20, 56),
                dot: Color::rgb(251, 191, 36),
                kicker_fg: Color::rgba(254, 243, 199, 215),
                headline_fg: Color::rgb(255, 255, 255),
                sub_fg: Color::rgba(241, 245, 249, 230),
                meta_fg: Color::rgba(226, 232, 240, 185),
                tile_bg: Color::rgba(12, 14, 24, 92),
                tile_border: Color::rgba(251, 191, 36, 52),
                tile_label_fg: Color::rgba(226, 232, 240, 200),
                tile_val_fg: Color::rgb(255, 255, 255),
                tile_kpi_fg: Color::rgb(254, 240, 138),
                tile_sub_fg: Color::rgba(226, 232, 240, 175),
            },
            HeroVisualState::Error => Self {
                stops: [
                    Color::rgb(88, 14, 24),
                    Color::rgb(153, 27, 27),
                    Color::rgb(190, 18, 60),
                ],
                glow_tr: Color::rgba(251, 113, 133, 78),
                border: Color::rgba(251, 113, 133, 130),
                specular: Color::rgba(255, 255, 255, 60),
                shadow: Color::rgba(28, 6, 12, 118),
                scrim: Color::rgba(22, 6, 10, 62),
                dot: Color::rgb(253, 164, 175),
                kicker_fg: Color::rgba(255, 228, 230, 220),
                headline_fg: Color::rgb(255, 255, 255),
                sub_fg: Color::rgba(255, 241, 242, 236),
                meta_fg: Color::rgba(254, 205, 211, 195),
                tile_bg: Color::rgba(28, 6, 12, 94),
                tile_border: Color::rgba(253, 164, 175, 56),
                tile_label_fg: Color::rgba(255, 228, 230, 205),
                tile_val_fg: Color::rgb(255, 255, 255),
                tile_kpi_fg: Color::rgb(254, 205, 211),
                tile_sub_fg: Color::rgba(255, 228, 230, 178),
            },
        }
    }
}

/// 浅彩磨砂玻璃 Agent 卡片主题令牌（空闲与运行基于同一套浅彩体系自然演进，绝不整卡变深）。
#[derive(Clone, Copy, Debug)]
pub struct AgentCardTokens {
    // 顶部细装饰条（空闲更细柔和，运行更清晰鲜明）
    pub top_bar: Color,
    pub top_bar_end: Color,

    // 卡片浅彩磨砂渐变底色（空闲略淡，运行略饱满但保持浅彩轻盈）
    pub idle_bg_stops: [Color; 3],
    pub active_bg_stops: [Color; 3],

    // 极克制的右上柔光
    pub idle_glow: Color,
    pub active_glow: Color,

    // 边框、顶部玻璃高光、柔影与分割线
    pub idle_border: Color,
    pub active_border: Color,
    pub idle_shadow: Color,
    pub active_shadow: Color,
    pub specular: Color,
    pub divider: Color,

    // 文字体系（在浅彩玻璃底上保持清晰高对比）
    pub title_fg: Color,
    pub label_fg: Color,
    pub muted_fg: Color,
    pub accent_fg: Color,
    pub active_kpi_fg: Color,

    // 状态徽章（空闲柔和 / 运行明亮）
    pub idle_pill_fg: Color,
    pub idle_pill_bg: Color,
    pub idle_pill_border: Color,
    pub active_pill_fg: Color,
    pub active_pill_bg: Color,
    pub active_pill_border: Color,
    pub active_dot: Color,

    // 底部当前任务信息条（磨砂通透感）
    pub sub_bg: Color,
    pub sub_border: Color,
    pub sub_active_fg: Color,
    pub sub_idle_fg: Color,
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub kind: ThemeKind,
    // 窗口与弥散背景
    pub window_bg: Color,
    pub bg_glow_tl: Color,
    pub bg_glow_tr: Color,
    pub bg_glow_bm: Color,
    pub header_bg: Color,
    pub status_bar_bg: Color,

    // 下方功能模块玻璃感卡片
    pub card_bg: Color,
    pub card_bg_bottom: Color,
    pub card_subtle_bg: Color,
    pub card_border_start: Color,
    pub card_border_end: Color,
    pub card_specular: Color,
    pub card_shadow: Color,
    pub divider: Color,

    // 文字层级
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,

    // 按钮层级
    pub primary_grad_a: Color,
    pub primary_grad_b: Color,
    pub primary_hover_a: Color,
    pub primary_hover_b: Color,
    pub primary_text: Color,

    pub tint_cyan_bg: Color,
    pub tint_cyan_hover: Color,
    pub tint_cyan_border: Color,
    pub tint_cyan_fg: Color,

    pub tint_indigo_bg: Color,
    pub tint_indigo_hover: Color,
    pub tint_indigo_border: Color,
    pub tint_indigo_fg: Color,

    pub outline_bg: Color,
    pub outline_hover: Color,
    pub outline_pressed: Color,
    pub outline_border: Color,

    pub btn_disabled_bg: Color,
    pub btn_disabled_border: Color,
    pub btn_disabled_text: Color,

    // Toggle Switch
    pub switch_on_a: Color,
    pub switch_on_b: Color,
    pub switch_off_bg: Color,
    pub switch_thumb: Color,

    // 语义状态色
    pub green: Color,
    pub green_bg: Color,
    pub green_border: Color,

    pub gray: Color,
    pub gray_bg: Color,
    pub gray_border: Color,

    pub yellow: Color,
    pub yellow_bg: Color,
    pub yellow_border: Color,

    pub red: Color,
    pub red_bg: Color,
    pub red_border: Color,

    pub blue: Color,
    pub blue_bg: Color,
    pub blue_border: Color,

    pub indigo: Color,
    pub indigo_bg: Color,
    pub indigo_border: Color,

    pub purple: Color,
    pub purple_bg: Color,
    pub purple_border: Color,

    // 两张浅彩磨砂玻璃 Agent 卡片
    pub codex_card: AgentCardTokens,
    pub agy_card: AgentCardTokens,
}

impl Palette {
    pub const fn for_kind(kind: ThemeKind) -> Self {
        match kind {
            ThemeKind::Dark => Self::dark(),
            ThemeKind::Light => Self::light(),
        }
    }

    /// 浅色主题：顶部深色主横幅 + 中部浅彩磨砂玻璃双卡（薄荷冰蓝 & 薰衣草粉紫）+ 下方清爽浅色模块。
    pub const fn light() -> Self {
        Self {
            kind: ThemeKind::Light,
            window_bg: Color::rgb(248, 250, 252), // #F8FAFC
            bg_glow_tl: Color::rgba(186, 230, 253, 130), // #E0F2FE
            bg_glow_tr: Color::rgba(221, 214, 254, 130), // #EDE9FE
            bg_glow_bm: Color::rgba(248, 250, 252, 0),
            header_bg: Color::rgba(255, 255, 255, 228),
            status_bar_bg: Color::rgba(241, 245, 249, 232),

            card_bg: Color::rgba(255, 255, 255, 232),
            card_bg_bottom: Color::rgba(250, 252, 255, 224),
            card_subtle_bg: Color::rgba(241, 245, 249, 210),
            card_border_start: Color::rgba(186, 205, 228, 175),
            card_border_end: Color::rgba(206, 198, 236, 175),
            card_specular: Color::rgba(255, 255, 255, 225),
            card_shadow: Color::rgba(15, 23, 42, 16),
            divider: Color::rgba(203, 213, 225, 130),

            text_primary: Color::rgb(15, 23, 42),
            text_secondary: Color::rgb(71, 85, 105),
            text_muted: Color::rgb(108, 124, 146),

            primary_grad_a: Color::rgb(37, 99, 235),
            primary_grad_b: Color::rgb(6, 182, 212),
            primary_hover_a: Color::rgb(29, 78, 216),
            primary_hover_b: Color::rgb(8, 145, 178),
            primary_text: Color::rgb(255, 255, 255),

            tint_cyan_bg: Color::rgba(224, 242, 254, 220),
            tint_cyan_hover: Color::rgba(186, 230, 253, 230),
            tint_cyan_border: Color::rgba(56, 189, 248, 150),
            tint_cyan_fg: Color::rgb(3, 105, 161),

            tint_indigo_bg: Color::rgba(237, 233, 254, 220),
            tint_indigo_hover: Color::rgba(221, 214, 254, 230),
            tint_indigo_border: Color::rgba(139, 92, 246, 135),
            tint_indigo_fg: Color::rgb(91, 33, 182),

            outline_bg: Color::rgba(255, 255, 255, 200),
            outline_hover: Color::rgba(241, 245, 249, 235),
            outline_pressed: Color::rgba(226, 232, 240, 240),
            outline_border: Color::rgba(203, 213, 225, 220),

            btn_disabled_bg: Color::rgba(241, 245, 249, 190),
            btn_disabled_border: Color::rgba(226, 232, 240, 200),
            btn_disabled_text: Color::rgb(158, 170, 186),

            switch_on_a: Color::rgb(16, 185, 129),
            switch_on_b: Color::rgb(6, 182, 212),
            switch_off_bg: Color::rgb(203, 213, 225),
            switch_thumb: Color::rgb(255, 255, 255),

            green: Color::rgb(5, 150, 105),
            green_bg: Color::rgb(209, 250, 229),
            green_border: Color::rgb(110, 231, 183),

            gray: Color::rgb(71, 85, 105),
            gray_bg: Color::rgb(241, 245, 249),
            gray_border: Color::rgb(203, 213, 225),

            yellow: Color::rgb(180, 83, 9),
            yellow_bg: Color::rgb(254, 243, 199),
            yellow_border: Color::rgb(252, 211, 77),

            red: Color::rgb(225, 29, 72),
            red_bg: Color::rgb(255, 228, 230),
            red_border: Color::rgb(253, 164, 175),

            blue: Color::rgb(2, 132, 199),
            blue_bg: Color::rgb(224, 242, 254),
            blue_border: Color::rgb(125, 211, 252),

            indigo: Color::rgb(79, 70, 229),
            indigo_bg: Color::rgb(224, 231, 255),
            indigo_border: Color::rgb(165, 180, 252),

            purple: Color::rgb(126, 34, 206),
            purple_bg: Color::rgb(243, 232, 255),
            purple_border: Color::rgb(216, 180, 254),

            // OpenAI Codex：浅薄荷青 → 冰蓝 (`#E6F9F5 → #EAF4FF`) + 顶条 `#10B981` + 深青灰字 `#0F3D3E`
            codex_card: AgentCardTokens {
                top_bar: Color::rgb(16, 185, 129), // #10B981
                top_bar_end: Color::rgb(14, 165, 233),
                idle_bg_stops: [
                    Color::rgba(238, 251, 248, 234), // 极轻薄荷白
                    Color::rgba(241, 249, 253, 234),
                    Color::rgba(242, 248, 255, 234), // 极轻冰蓝白
                ],
                active_bg_stops: [
                    Color::rgba(230, 249, 245, 242), // #E6F9F5 浅薄荷青
                    Color::rgba(232, 246, 250, 242),
                    Color::rgba(234, 244, 255, 242), // #EAF4FF 浅冰蓝
                ],
                idle_glow: Color::rgba(16, 185, 129, 16),
                active_glow: Color::rgba(16, 185, 129, 40),
                idle_border: Color::rgba(16, 185, 129, 78),
                active_border: Color::rgba(16, 185, 129, 178),
                idle_shadow: Color::rgba(15, 61, 62, 14),
                active_shadow: Color::rgba(16, 185, 129, 34),
                specular: Color::rgba(255, 255, 255, 225),
                divider: Color::rgba(15, 61, 62, 28),
                title_fg: Color::rgb(15, 61, 62), // #0F3D3E 深青灰
                label_fg: Color::rgb(46, 98, 100),
                muted_fg: Color::rgb(86, 130, 132),
                accent_fg: Color::rgb(4, 120, 87),      // #047857
                active_kpi_fg: Color::rgb(5, 150, 105), // #059669
                idle_pill_fg: Color::rgb(64, 104, 106),
                idle_pill_bg: Color::rgba(255, 255, 255, 178),
                idle_pill_border: Color::rgba(15, 61, 62, 48),
                active_pill_fg: Color::rgb(6, 95, 70),
                active_pill_bg: Color::rgba(167, 243, 208, 200),
                active_pill_border: Color::rgba(16, 185, 129, 180),
                active_dot: Color::rgb(16, 185, 129),
                sub_bg: Color::rgba(255, 255, 255, 178),
                sub_border: Color::rgba(16, 185, 129, 55),
                sub_active_fg: Color::rgb(15, 61, 62),
                sub_idle_fg: Color::rgb(90, 132, 134),
            },
            // Google Antigravity：浅薰衣草 → 淡粉紫 (`#F2ECFF → #FCEEF8`) + 顶条 `#8B5CF6` + 深靛蓝字 `#2E1065`
            agy_card: AgentCardTokens {
                top_bar: Color::rgb(139, 92, 246), // #8B5CF6
                top_bar_end: Color::rgb(236, 72, 153),
                idle_bg_stops: [
                    Color::rgba(247, 243, 255, 234), // 极轻薰衣草白
                    Color::rgba(250, 244, 253, 234),
                    Color::rgba(253, 246, 251, 234), // 极轻粉紫白
                ],
                active_bg_stops: [
                    Color::rgba(242, 236, 255, 242), // #F2ECFF 浅薰衣草
                    Color::rgba(247, 237, 252, 242),
                    Color::rgba(252, 238, 248, 242), // #FCEEF8 淡粉紫
                ],
                idle_glow: Color::rgba(139, 92, 246, 16),
                active_glow: Color::rgba(139, 92, 246, 38),
                idle_border: Color::rgba(139, 92, 246, 78),
                active_border: Color::rgba(139, 92, 246, 178),
                idle_shadow: Color::rgba(46, 16, 101, 14),
                active_shadow: Color::rgba(139, 92, 246, 34),
                specular: Color::rgba(255, 255, 255, 225),
                divider: Color::rgba(46, 16, 101, 28),
                title_fg: Color::rgb(46, 16, 101), // #2E1065 深靛蓝
                label_fg: Color::rgb(91, 62, 140),
                muted_fg: Color::rgb(122, 98, 164),
                accent_fg: Color::rgb(109, 40, 217), // #6D28D9
                active_kpi_fg: Color::rgb(124, 58, 237), // #7C3AED
                idle_pill_fg: Color::rgb(98, 74, 142),
                idle_pill_bg: Color::rgba(255, 255, 255, 178),
                idle_pill_border: Color::rgba(46, 16, 101, 48),
                active_pill_fg: Color::rgb(91, 33, 182),
                active_pill_bg: Color::rgba(221, 214, 254, 210),
                active_pill_border: Color::rgba(139, 92, 246, 180),
                active_dot: Color::rgb(139, 92, 246),
                sub_bg: Color::rgba(255, 255, 255, 178),
                sub_border: Color::rgba(139, 92, 246, 55),
                sub_active_fg: Color::rgb(46, 16, 101),
                sub_idle_fg: Color::rgb(124, 100, 166),
            },
        }
    }

    /// 深色主题：顶部深邃主横幅 + 中部轻盈浅彩磨砂玻璃双卡（保持轻盈清透，与顶部 Hero 明确区分不撞层）。
    pub const fn dark() -> Self {
        Self {
            kind: ThemeKind::Dark,
            window_bg: Color::rgb(11, 17, 32), // #0B1120
            bg_glow_tl: Color::rgba(14, 165, 233, 24),
            bg_glow_tr: Color::rgba(139, 92, 246, 26),
            bg_glow_bm: Color::rgba(16, 185, 129, 14),
            header_bg: Color::rgba(15, 23, 42, 224),
            status_bar_bg: Color::rgba(8, 13, 25, 235),

            card_bg: Color::rgba(20, 29, 46, 226),
            card_bg_bottom: Color::rgba(24, 35, 56, 218),
            card_subtle_bg: Color::rgba(30, 41, 59, 145),
            card_border_start: Color::rgba(56, 189, 248, 56),
            card_border_end: Color::rgba(139, 92, 246, 52),
            card_specular: Color::rgba(255, 255, 255, 26),
            card_shadow: Color::rgba(2, 6, 18, 92),
            divider: Color::rgba(148, 163, 184, 34),

            text_primary: Color::rgb(241, 245, 249),
            text_secondary: Color::rgb(176, 190, 210),
            text_muted: Color::rgb(122, 139, 166),

            primary_grad_a: Color::rgb(37, 99, 235),
            primary_grad_b: Color::rgb(6, 182, 212),
            primary_hover_a: Color::rgb(59, 130, 246),
            primary_hover_b: Color::rgb(34, 211, 238),
            primary_text: Color::rgb(255, 255, 255),

            tint_cyan_bg: Color::rgba(6, 182, 212, 28),
            tint_cyan_hover: Color::rgba(6, 182, 212, 48),
            tint_cyan_border: Color::rgba(34, 211, 238, 86),
            tint_cyan_fg: Color::rgb(165, 243, 252),

            tint_indigo_bg: Color::rgba(99, 102, 241, 30),
            tint_indigo_hover: Color::rgba(99, 102, 241, 52),
            tint_indigo_border: Color::rgba(129, 140, 248, 88),
            tint_indigo_fg: Color::rgb(199, 210, 254),

            outline_bg: Color::rgba(30, 41, 59, 90),
            outline_hover: Color::rgba(51, 65, 85, 140),
            outline_pressed: Color::rgba(15, 23, 42, 160),
            outline_border: Color::rgba(148, 163, 184, 72),

            btn_disabled_bg: Color::rgba(17, 24, 39, 110),
            btn_disabled_border: Color::rgba(71, 85, 105, 52),
            btn_disabled_text: Color::rgb(92, 106, 128),

            switch_on_a: Color::rgb(16, 185, 129),
            switch_on_b: Color::rgb(6, 182, 212),
            switch_off_bg: Color::rgb(55, 68, 92),
            switch_thumb: Color::rgb(248, 250, 252),

            green: Color::rgb(52, 211, 153),
            green_bg: Color::rgba(16, 185, 129, 34),
            green_border: Color::rgba(52, 211, 153, 95),

            gray: Color::rgb(148, 163, 184),
            gray_bg: Color::rgba(148, 163, 184, 26),
            gray_border: Color::rgba(148, 163, 184, 72),

            yellow: Color::rgb(251, 191, 36),
            yellow_bg: Color::rgba(245, 158, 11, 34),
            yellow_border: Color::rgba(251, 191, 36, 98),

            red: Color::rgb(251, 113, 133),
            red_bg: Color::rgba(244, 63, 94, 36),
            red_border: Color::rgba(251, 113, 133, 102),

            blue: Color::rgb(56, 189, 248),
            blue_bg: Color::rgba(56, 189, 248, 30),
            blue_border: Color::rgba(56, 189, 248, 90),

            indigo: Color::rgb(129, 140, 248),
            indigo_bg: Color::rgba(99, 102, 241, 32),
            indigo_border: Color::rgba(129, 140, 248, 92),

            purple: Color::rgb(192, 132, 252),
            purple_bg: Color::rgba(168, 85, 247, 32),
            purple_border: Color::rgba(192, 132, 252, 95),

            // 深色主题下的 Codex 卡片：轻盈冰青磨砂浅灰蓝玻璃（绝不深绿撞色 Hero）
            codex_card: AgentCardTokens {
                top_bar: Color::rgb(16, 185, 129),
                top_bar_end: Color::rgb(56, 189, 248),
                idle_bg_stops: [
                    Color::rgba(24, 36, 52, 224),
                    Color::rgba(24, 38, 56, 224),
                    Color::rgba(25, 39, 60, 224),
                ],
                active_bg_stops: [
                    Color::rgba(27, 47, 60, 232), // 比 Hero 更浅、更偏冰蓝磨砂
                    Color::rgba(28, 49, 66, 232),
                    Color::rgba(29, 48, 70, 232),
                ],
                idle_glow: Color::rgba(16, 185, 129, 18),
                active_glow: Color::rgba(45, 212, 191, 44),
                idle_border: Color::rgba(52, 211, 153, 62),
                active_border: Color::rgba(52, 211, 153, 165),
                idle_shadow: Color::rgba(2, 6, 18, 82),
                active_shadow: Color::rgba(16, 185, 129, 46),
                specular: Color::rgba(204, 251, 241, 42),
                divider: Color::rgba(148, 163, 184, 38),
                title_fg: Color::rgb(240, 253, 250),
                label_fg: Color::rgb(168, 194, 206),
                muted_fg: Color::rgb(122, 146, 164),
                accent_fg: Color::rgb(94, 234, 212),
                active_kpi_fg: Color::rgb(52, 211, 153),
                idle_pill_fg: Color::rgb(160, 178, 196),
                idle_pill_bg: Color::rgba(15, 23, 42, 120),
                idle_pill_border: Color::rgba(148, 163, 184, 65),
                active_pill_fg: Color::rgb(110, 231, 183),
                active_pill_bg: Color::rgba(16, 185, 129, 46),
                active_pill_border: Color::rgba(52, 211, 153, 150),
                active_dot: Color::rgb(52, 211, 153),
                sub_bg: Color::rgba(15, 26, 40, 148),
                sub_border: Color::rgba(52, 211, 153, 52),
                sub_active_fg: Color::rgb(224, 248, 246),
                sub_idle_fg: Color::rgb(130, 150, 168),
            },
            // 深色主题下的 Antigravity 卡片：轻盈薰衣草粉紫磨砂玻璃（克制柔和，与 Codex 明显区分）
            agy_card: AgentCardTokens {
                top_bar: Color::rgb(139, 92, 246),
                top_bar_end: Color::rgb(244, 114, 182),
                idle_bg_stops: [
                    Color::rgba(28, 30, 52, 224),
                    Color::rgba(31, 31, 56, 224),
                    Color::rgba(36, 31, 56, 224),
                ],
                active_bg_stops: [
                    Color::rgba(38, 36, 68, 232), // 轻盈柔紫磨砂，不沉重不压抑
                    Color::rgba(43, 37, 72, 232),
                    Color::rgba(50, 36, 70, 232),
                ],
                idle_glow: Color::rgba(139, 92, 246, 18),
                active_glow: Color::rgba(167, 139, 250, 46),
                idle_border: Color::rgba(167, 139, 250, 62),
                active_border: Color::rgba(167, 139, 250, 168),
                idle_shadow: Color::rgba(2, 6, 18, 82),
                active_shadow: Color::rgba(139, 92, 246, 48),
                specular: Color::rgba(237, 233, 254, 42),
                divider: Color::rgba(148, 163, 184, 38),
                title_fg: Color::rgb(245, 243, 255),
                label_fg: Color::rgb(184, 178, 212),
                muted_fg: Color::rgb(138, 132, 168),
                accent_fg: Color::rgb(216, 180, 254),
                active_kpi_fg: Color::rgb(192, 132, 252),
                idle_pill_fg: Color::rgb(172, 168, 200),
                idle_pill_bg: Color::rgba(15, 23, 42, 120),
                idle_pill_border: Color::rgba(148, 163, 184, 65),
                active_pill_fg: Color::rgb(221, 214, 254),
                active_pill_bg: Color::rgba(139, 92, 246, 48),
                active_pill_border: Color::rgba(167, 139, 250, 155),
                active_dot: Color::rgb(192, 132, 252),
                sub_bg: Color::rgba(18, 18, 40, 148),
                sub_border: Color::rgba(167, 139, 250, 52),
                sub_active_fg: Color::rgb(240, 236, 255),
                sub_idle_fg: Color::rgb(142, 136, 172),
            },
        }
    }
}
