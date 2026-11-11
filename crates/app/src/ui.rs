//! 各页签共用的小控件：带标签的输入框、开关按钮、弹层外框、空状态。

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    input::{Input, InputState},
    *,
};
use gpui_kit::assets::IconName;
use gpui_kit::*;

use crate::theme;

/// 小号灰色标签
pub fn caption(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_xs().text_color(cx.theme().muted_foreground).child(text.into())
}

/// 标签 + 输入框，纵向排列，横向可伸缩
pub fn field(label: &str, input: &Entity<InputState>, cx: &App) -> Div {
    v_flex().gap_1().flex_1().min_w_0().child(caption(label.to_string(), cx)).child(Input::new(input))
}

/// 分段 / 开关按钮：选中为 primary，否则 outline；点击回调由调用方加
pub fn toggle(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Button {
    let b = Button::new(id).small().label(label);
    if on { b.primary() } else { b.outline() }
}

/// 居中空状态提示
pub fn empty(text: impl Into<SharedString>, cx: &App) -> Div {
    div().size_full().flex().items_center().justify_center().p_4().text_sm().text_color(cx.theme().muted_foreground).child(text.into())
}

/// 模态弹层：半透明遮罩 + 居中面板
pub fn overlay(width: f32, body: impl IntoElement, cx: &App) -> Div {
    let theme = cx.theme();
    div().absolute().size_full().top_0().left_0().bg(gpui_kit::black().opacity(0.5)).flex().justify_center().items_start().pt(px(90.)).child(
        div()
            .id("modal")
            .occlude()
            .w(px(width))
            .max_h(px(680.))
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded_xl()
            .shadow_lg()
            .overflow_hidden()
            .child(body),
    )
}

/// 一块带标题的区域外框（管理页、记忆页用）
pub fn section(title: &str, cx: &App) -> Div {
    let theme = cx.theme();
    v_flex().gap_2().p_3().rounded_lg().border_1().border_color(theme.border).child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(title.to_string()))
}

fn dark(cx: &App) -> bool {
    cx.theme().mode.is_dark()
}

/// 圆角小徽标（L0 / L1 / L2、类型标签）
pub fn chip(text: impl Into<SharedString>, color: Hsla, cx: &App) -> Div {
    div()
        .flex_shrink_0()
        .px(px(6.))
        .h(px(18.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .bg(color.opacity(if dark(cx) { 0.16 } else { 0.12 }))
        .text_color(color)
        .text_size(px(11.))
        .font_family(cx.theme().mono_font_family.clone())
        .child(text.into())
}

/// L0 / L1 / L2 徽标
pub fn level_chip(level: u8, cx: &App) -> Div {
    chip(format!("L{level}"), theme::level_color(level, dark(cx)), cx)
}

/// 分数条：小型水平进度条 + 数值
/// `max` 是当前结果里的最高分：条长按相对值画，哈希向量的绝对分数很低，直接画会看不见
pub fn score_bar(score: f32, max: f32, cx: &App) -> Div {
    let t = cx.theme();
    let w = 30.0;
    h_flex()
        .gap_1p5()
        .items_center()
        .flex_shrink_0()
        .child(div().w(px(w)).h(px(4.)).rounded_full().bg(t.muted_foreground.opacity(0.25)).child(div().h_full().w(px(w * if max > 0.0 { (score / max).clamp(0.0, 1.0) } else { 0.0 })).rounded_full().bg(theme::accent(dark(cx)))).flex_shrink_0())
        .child(div().text_size(px(11.)).font_family(t.mono_font_family.clone()).child(format!("{score:.2}")))
}

/// URI 分段着色：前缀弱化，末段高亮；等宽字体，单行截断
pub fn uri_text(uri: &str, cx: &App) -> Div {
    let t = cx.theme();
    let (prefix, last) = match uri.trim_end_matches('/').rfind('/') {
        Some(i) if i >= "hippo://".len() - 1 => (&uri[..=i], &uri[i + 1..]),
        _ => ("", uri),
    };
    h_flex()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .font_family(t.mono_font_family.clone())
        .child(div().text_color(t.muted_foreground).child(prefix.to_string()))
        .child(div().font_weight(FontWeight::MEDIUM).child(last.to_string()))
}

/// 空状态：图标 + 标题 + 说明；调用方再 `.child(按钮)` 加主操作
pub fn empty_state(icon: IconName, title: &str, hint: &str, cx: &App) -> Div {
    let t = cx.theme();
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .p_6()
        .child(div().size(px(44.)).flex().items_center().justify_center().rounded(px(10.)).bg(theme::accent(dark(cx)).opacity(0.12)).child(Icon::new(icon).size_5().text_color(theme::accent(dark(cx)))))
        .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(title.to_string()))
        .child(div().text_xs().text_color(t.muted_foreground).max_w(px(320.)).text_center().child(hint.to_string()))
}

/// 骨架行：加载中的占位
pub fn skeleton_rows(n: usize, cx: &App) -> Div {
    let t = cx.theme();
    v_flex().gap_2().p_3().children((0..n).map(|i| {
        let w = [180., 140., 200., 120., 160., 190., 130.][i % 7];
        div().h(px(10.)).w(px(w)).rounded(px(3.)).bg(t.muted.opacity(0.6))
    }))
}

/// 卡片：标题行（徽标 + 说明）+ 内容
pub fn card(badge: Option<(u8, &str)>, title: &str, hint: &str, body: impl IntoElement, cx: &App) -> Div {
    let t = cx.theme();
    v_flex()
        .size_full()
        .rounded(px(8.))
        .border_1()
        .border_color(t.border)
        .bg(t.sidebar)
        .overflow_hidden()
        .child(
            h_flex()
                .h(px(36.))
                .px_3()
                .gap_2()
                .items_center()
                .flex_shrink_0()
                .border_b_1()
                .border_color(t.border)
                .children(badge.map(|(l, _)| level_chip(l, cx)))
                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(title.to_string()))
                .child(div().text_xs().text_color(t.muted_foreground).child(hint.to_string())),
        )
        .child(div().flex_1().min_h_0().p_3().child(body))
}
