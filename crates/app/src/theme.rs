//! 视觉令牌：一个冷青色强调色 + 三档弱色徽标。其余颜色全部来自 gpui-kit 主题，保证深浅色都可读。
//! 设计方向：技术型、高信息密度的开发者工具（参考 Linear / Zed / TablePlus 的克制质感）：
//! 1px 细边框分隔、无大色块、等宽字体显示 URI、强调色只用于选中 / 进度 / 目录。

use gpui_kit::component::*;
use gpui_kit::*;

/// 唯一强调色：冷青。深色下提亮，浅色下压暗以保证对比度
pub fn accent(dark: bool) -> Hsla {
    if dark { hsla(186. / 360., 0.62, 0.52, 1.) } else { hsla(188. / 360., 0.85, 0.28, 1.) }
}

/// 分层徽标颜色：L0 青 / L1 琥珀 / L2 蓝灰，彼此区分又不抢眼
pub fn level_color(level: u8, dark: bool) -> Hsla {
    match (level, dark) {
        (0, d) => accent(d),
        (1, true) => hsla(38. / 360., 0.85, 0.60, 1.),
        (1, false) => hsla(32. / 360., 0.90, 0.36, 1.),
        (_, true) => hsla(220. / 360., 0.60, 0.72, 1.),
        (_, false) => hsla(222. / 360., 0.55, 0.42, 1.),
    }
}

/// 切换深浅色并套用强调色（Theme::change 会重载内置主题，所以每次切换后都要再套一次）
pub fn apply(dark: bool, cx: &mut gpui_kit::App) {
    Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    let a = accent(dark);
    let fg = if dark { hsla(190. / 360., 0.5, 0.06, 1.) } else { hsla(0., 0., 1., 1.) };
    Theme::update(cx, |t| {
        t.colors.primary = a;
        t.colors.primary_hover = Hsla { l: (a.l + 0.06).min(0.9), ..a };
        t.colors.primary_active = Hsla { l: (a.l - 0.06).max(0.1), ..a };
        t.colors.primary_foreground = fg;
        t.colors.ring = a;
    });
}
