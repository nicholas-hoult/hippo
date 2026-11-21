//! 弹层：新建目录、重命名 / 移动、删除确认、添加关联。导入对话框见 import.rs。

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    *,
};
use gpui_kit::assets::IconName;
use gpui_kit::*;
use serde_json::json;

use crate::app::{Workbench, Confirm, Modal, new_input};
use crate::ui;
use crate::util::{base_name, join_uri};
use crate::worker::Tag;

impl Workbench {
    pub fn open_new_dir(&mut self, parent: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = new_input(window, cx, "目录名，如 notes", "");
        let h = input.read(cx).focus_handle(cx);
        window.defer(cx, move |window, cx| h.focus(window, cx));
        self.modal = Modal::NewDir { parent, input };
        cx.notify();
    }

    pub fn open_move(&mut self, from: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = new_input(window, cx, "新的完整 URI", &from);
        self.modal = Modal::Move { from, input };
        cx.notify();
    }

    fn footer(&self, ok_label: &'static str, danger: bool, cx: &mut Context<Self>, on_ok: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) -> Div {
        let ok = Button::new("modal-ok").small().label(ok_label);
        let ok = if danger { ok.danger() } else { ok.primary() };
        h_flex()
            .gap_2()
            .justify_end()
            .pt_2()
            .child(Button::new("modal-cancel").ghost().small().label("取消").on_click(cx.listener(|this, _, _, cx| {
                this.modal = Modal::None;
                cx.notify();
            })))
            .child(ok.on_click(cx.listener(move |this, _, w, cx| on_ok(this, w, cx))))
    }

    pub fn render_modal(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let title = |t: &str| div().text_lg().font_weight(FontWeight::SEMIBOLD).child(t.to_string());
        match &self.modal {
            Modal::None => None,
            Modal::Import(_) => Some(self.render_import(cx).into_any_element()),
            Modal::NewDir { parent, input } => {
                let (parent, input) = (parent.clone(), input.clone());
                let p2 = parent.clone();
                let i2 = input.clone();
                let body = v_flex()
                    .p_5()
                    .gap_3()
                    .child(title("新建目录"))
                    .child(ui::caption(format!("位置：{parent}"), cx))
                    .child(ui::field("名称", &input, cx))
                    .child(self.footer("创建", false, cx, move |this, _, cx| {
                        let name = i2.read(cx).value().trim().to_string();
                        if name.is_empty() {
                            return;
                        }
                        let uri = join_uri(&p2, &name);
                        this.backend.call(Tag::Mkdir(uri.clone()), "fs.mkdir", json!({"uri": uri}));
                        this.modal = Modal::None;
                        cx.notify();
                    }));
                Some(ui::overlay(480., body, cx).into_any_element())
            }
            Modal::Move { from, input } => {
                let (from, input) = (from.clone(), input.clone());
                let (f2, i2) = (from.clone(), input.clone());
                let body = v_flex()
                    .p_5()
                    .gap_3()
                    .child(title("重命名 / 移动"))
                    .child(ui::caption(format!("原位置：{from}（{}）", base_name(&from)), cx))
                    .child(ui::field("新 URI", &input, cx))
                    .child(self.footer("移动", false, cx, move |this, _, cx| {
                        let to = i2.read(cx).value().trim().to_string();
                        if to.is_empty() || to == f2 {
                            return;
                        }
                        this.backend.call(Tag::Mv { from: f2.clone(), to: to.clone() }, "fs.mv", json!({"from_uri": f2, "to_uri": to}));
                        this.modal = Modal::None;
                        cx.notify();
                    }));
                Some(ui::overlay(560., body, cx).into_any_element())
            }
            Modal::Confirm { text, action } => {
                let text = text.clone();
                let action = match action {
                    Confirm::Rm(u) => Confirm::Rm(u.clone()),
                    Confirm::DelSession(s) => Confirm::DelSession(s.clone()),
                    Confirm::CloseTab(i) => Confirm::CloseTab(*i),
                    Confirm::Reindex => Confirm::Reindex,
                };
                let theme = cx.theme().clone();
                let body = v_flex()
                    .p_5()
                    .gap_3()
                    .child(h_flex().gap_2().items_center().text_color(theme.warning).child(Icon::new(IconName::TriangleAlert).size_5()).child(div().font_weight(FontWeight::SEMIBOLD).child("请确认")))
                    .child(div().text_sm().child(text))
                    .child(self.footer("确定", true, cx, move |this, _, cx| {
                        this.modal = Modal::None;
                        match &action {
                            Confirm::Rm(u) => this.backend.call(Tag::Rm(u.clone()), "fs.rm", json!({"uri": u, "recursive": true})),
                            Confirm::DelSession(s) => this.backend.call(Tag::SessDelete, "sessions.delete", json!({"session_id": s})),
                            Confirm::CloseTab(id) => this.close_tab_id(*id, cx),
                            Confirm::Reindex => this.backend.call(Tag::Reindex, "system.reindex", json!({"wait": false})),
                        }
                        cx.notify();
                    }));
                Some(ui::overlay(460., body, cx).into_any_element())
            }
            Modal::Link { tab, to, reason } => {
                let (tab, to, reason) = (*tab, to.clone(), reason.clone());
                let (to2, reason2) = (to.clone(), reason.clone());
                let body = v_flex()
                    .p_5()
                    .gap_3()
                    .child(title("添加关联"))
                    .child(ui::field("目标 URI", &to, cx))
                    .child(ui::field("原因（可选）", &reason, cx))
                    .child(self.footer("添加", false, cx, move |this, _, cx| {
                        let target = to2.read(cx).value().trim().to_string();
                        if target.is_empty() {
                            return;
                        }
                        let why = reason2.read(cx).value().trim().to_string();
                        let from = this.viewer_mut(tab).map(|v| v.uri.clone());
                        if let Some(from) = from {
                            this.backend.call(Tag::Link(tab), "relations.link", json!({"from_uri": from, "to_uris": [target], "reason": why}));
                        }
                        this.modal = Modal::None;
                        cx.notify();
                    }));
                Some(ui::overlay(520., body, cx).into_any_element())
            }
        }
    }
}
