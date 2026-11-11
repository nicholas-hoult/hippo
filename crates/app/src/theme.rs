//! 视觉令牌。设计方向：冷色石板底 + 单一青色强调色，分层靠「底色明度」而不是粗边框
//! （参考 Linear / Zed 的克制质感）。URI 用等宽字体，强调色只用于选中 / 进度 / 主操作。
//!
//! 注意：gpui-kit 的按钮读的是 `button_primary*` 令牌，不是 `primary`，两者都要设。

use gpui_kit::component::*;
use gpui_kit::*;

/// 唯一强调色：冷青。深色下提亮，浅色下压暗以保证对比度
pub fn accent(dark: bool) -> Hsla {
    if dark { hsla(184. / 360., 0.58, 0.50, 1.) } else { hsla(188. / 360., 0.85, 0.28, 1.) }
}

/// 分层徽标颜色：L0 青 / L1 琥珀 / L2 蓝紫灰，彼此区分又不抢眼
pub fn level_color(level: u8, dark: bool) -> Hsla {
    match (level, dark) {
        (0, d) => accent(d),
        (1, true) => hsla(38. / 360., 0.85, 0.60, 1.),
        (1, false) => hsla(32. / 360., 0.90, 0.36, 1.),
        (_, true) => hsla(224. / 360., 0.70, 0.74, 1.),
        (_, false) => hsla(222. / 360., 0.55, 0.42, 1.),
    }
}

fn slate(l: f32) -> Hsla {
    hsla(218. / 360., 0.18, l, 1.)
}

/// 切换深浅色并套用调色板（Theme::change 会重载内置主题，所以改色必须在它之后单独 update）
pub fn apply(dark: bool, cx: &mut gpui_kit::App) {
    Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    let a = accent(dark);
    let on_accent = if dark { hsla(190. / 360., 0.6, 0.05, 1.) } else { hsla(0., 0., 1., 1.) };
    let hover = Hsla { l: (a.l + 0.06).min(0.9), ..a };
    let active = Hsla { l: (a.l - 0.06).max(0.1), ..a };
    Theme::update(cx, |t| {
        let c = &mut t.colors;
        c.primary = a;
        c.primary_hover = hover;
        c.primary_active = active;
        c.primary_foreground = on_accent;
        c.button_primary = a;
        c.button_primary_hover = hover;
        c.button_primary_active = active;
        c.button_primary_foreground = on_accent;
        c.ring = a;
        c.link = a;
        c.selection = a.opacity(0.28);
        c.list_active_border = a;
        if dark {
            c.background = slate(0.085);
            c.sidebar = slate(0.105);
            c.title_bar = slate(0.105);
            c.title_bar_border = slate(0.17);
            c.sidebar_border = slate(0.17);
            c.border = slate(0.18);
            c.input = slate(0.22);
            c.popover = slate(0.125);
            c.muted = slate(0.15);
            c.muted_foreground = slate(0.62);
            c.foreground = slate(0.92);
            c.sidebar_foreground = slate(0.92);
            c.popover_foreground = slate(0.92);
            c.accent = a.opacity(0.12);
            c.accent_foreground = slate(0.95);
            c.list_hover = slate(0.14);
            c.list_active = a.opacity(0.14);
            c.tab_bar = slate(0.085);
            c.table = slate(0.085);
            c.table_even = slate(0.085);
            c.table_head = slate(0.105);
            c.table_head_foreground = slate(0.62);
            c.table_hover = slate(0.13);
            c.table_row_border = slate(0.14);
            c.secondary = slate(0.17);
            c.secondary_hover = slate(0.2);
            c.button = slate(0.16);
            c.button_hover = slate(0.2);
            c.button_active = slate(0.23);
            c.button_foreground = slate(0.92);
        }
    });
}
