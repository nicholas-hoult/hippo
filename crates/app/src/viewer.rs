//! 节点查看器标签：L0 摘要 / L1 概览 / L2 正文（目录则是子项列表），关联，文件编辑保存。

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    input::{Editor, EditorState, InputState},
    *,
};
use gpui_kit::assets::IconName;
use gpui_kit::{prelude::FluentBuilder, *};
use serde_json::{Value, json};

use crate::app::{Workbench, Modal, TabKind};
use crate::tree::Node;
use crate::ui;
use crate::util::{fmt_size, fmt_time, jstr};
use crate::worker::Tag;

#[derive(Clone, Copy, PartialEq)]
pub enum Sub {
    L0,
    L1,
    L2,
}

pub struct ViewerTab {
    pub uri: String,
    pub info: Option<Node>,
    pub sub: Sub,
    pub e0: Entity<EditorState>,
    pub e1: Entity<EditorState>,
    pub e2: Entity<EditorState>,
    /// 最近一次从内核载入 / 保存的正文，用来判断是否有未保存修改
    pub loaded2: String,
    pub children: Vec<Node>,
    pub relations: Vec<(String, String)>,
    pub msg: Option<(bool, String)>,
}

fn new_editor(window: &mut Window, cx: &mut Context<Workbench>, line_numbers: bool) -> Entity<EditorState> {
    cx.new(|cx| EditorState::new(window, cx).soft_wrap(true).line_number(line_numbers))
}

fn set_text(e: &Entity<EditorState>, text: String, window: &mut Window, cx: &mut Context<Workbench>) {
    e.update(cx, |s, cx| s.set_value(text, window, cx));
}

impl Workbench {
    pub fn viewer_mut(&mut self, id: u64) -> Option<&mut ViewerTab> {
        self.tabs.iter_mut().find(|t| t.id == id).and_then(|t| match &mut t.kind {
            TabKind::Viewer(v) => Some(v),
            _ => None,
        })
    }

    /// 打开（或切到已有的）URI 查看器
    pub fn open_viewer(&mut self, uri: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| matches!(&t.kind, TabKind::Viewer(v) if v.uri == uri)) {
            self.active = ix;
            cx.notify();
            return;
        }
        let v = ViewerTab {
            uri: uri.to_string(),
            info: None,
            sub: Sub::L1,
            e0: new_editor(window, cx, false),
            e1: new_editor(window, cx, false),
            e2: new_editor(window, cx, true),
            loaded2: String::new(),
            children: vec![],
            relations: vec![],
            msg: None,
        };
        let id = self.push_tab(TabKind::Viewer(v));
        self.viewer_reload(id);
        cx.notify();
    }

    pub fn viewer_reload(&mut self, id: u64) {
        let Some(v) = self.viewer_mut(id) else { return };
        let uri = v.uri.clone();
        v.msg = None;
        let a = json!({"uri": uri});
        self.backend.call(Tag::Stat(id), "fs.stat", a.clone());
        self.backend.call(Tag::Abstract(id), "content.abstract", a.clone());
        self.backend.call(Tag::Overview(id), "content.overview", a.clone());
        self.backend.call(Tag::Relations(id), "relations.list", a);
    }

    pub fn viewer_save(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(v) = self.viewer_mut(id) else { return };
        let (uri, e2) = (v.uri.clone(), v.e2.clone());
        let content = e2.read(cx).value().to_string();
        v.msg = Some((false, "保存中…".into()));
        self.backend.call(Tag::Write(id), "content.write", json!({"uri": uri, "content": content}));
        cx.notify();
    }

    pub fn viewer_reply(&mut self, tag: Tag, res: Result<Value, String>, window: &mut Window, cx: &mut Context<Self>) {
        let id = match &tag {
            Tag::Stat(i) | Tag::Abstract(i) | Tag::Overview(i) | Tag::Read(i) | Tag::Children(i) | Tag::Relations(i) | Tag::Write(i) | Tag::Link(i) | Tag::Unlink(i) => *i,
            _ => return,
        };
        let Some(v) = self.viewer_mut(id) else { return };
        let uri = v.uri.clone();
        let (e0, e1, e2) = (v.e0.clone(), v.e1.clone(), v.e2.clone());
        let text = |r: &Result<Value, String>| match r {
            Ok(x) => x.as_str().unwrap_or("").to_string(),
            Err(e) => format!("读取失败：{e}"),
        };
        match tag {
            Tag::Abstract(_) => set_text(&e0, text(&res), window, cx),
            Tag::Overview(_) => set_text(&e1, text(&res), window, cx),
            Tag::Stat(_) => match res {
                Ok(val) => {
                    let node = Node::from_json(&val);
                    let is_dir = node.as_ref().is_some_and(|n| n.is_dir);
                    if let Some(v) = self.viewer_mut(id) {
                        v.sub = if is_dir { Sub::L1 } else { Sub::L2 };
                        v.info = node;
                    }
                    if is_dir {
                        self.backend.call(Tag::Children(id), "fs.ls", json!({"uri": uri}));
                    } else {
                        self.backend.call(Tag::Read(id), "content.read", json!({"uri": uri}));
                    }
                }
                Err(e) => {
                    if let Some(v) = self.viewer_mut(id) {
                        v.msg = Some((true, e));
                    }
                }
            },
            Tag::Read(_) => {
                let t = text(&res);
                if let Some(v) = self.viewer_mut(id) {
                    v.loaded2 = if res.is_ok() { t.clone() } else { String::new() };
                }
                set_text(&e2, t, window, cx);
            }
            Tag::Children(_) => {
                if let Some(v) = self.viewer_mut(id) {
                    match res {
                        Ok(val) => v.children = val.as_array().map(|a| a.iter().filter_map(Node::from_json).collect()).unwrap_or_default(),
                        Err(e) => v.msg = Some((true, e)),
                    }
                }
            }
            Tag::Relations(_) => {
                if let (Some(v), Ok(val)) = (self.viewer_mut(id), res) {
                    v.relations = val.as_array().map(|a| a.iter().map(|r| (jstr(r, "uri"), jstr(r, "reason"))).collect()).unwrap_or_default();
                }
            }
            Tag::Write(_) => match res {
                Ok(_) => {
                    let cur = e2.read(cx).value().to_string();
                    if let Some(v) = self.viewer_mut(id) {
                        v.loaded2 = cur;
                        v.msg = Some((false, "已保存".into()));
                    }
                    self.toast_ok("已保存");
                    let a = json!({"uri": uri});
                    self.backend.call(Tag::Stat(id), "fs.stat", a.clone());
                    self.backend.call(Tag::Abstract(id), "content.abstract", a.clone());
                    self.backend.call(Tag::Overview(id), "content.overview", a);
                    self.request_status();
                }
                Err(e) => {
                    if let Some(v) = self.viewer_mut(id) {
                        v.msg = Some((true, format!("保存失败：{e}")));
                    }
                }
            },
            Tag::Link(_) | Tag::Unlink(_) => match res {
                Ok(_) => self.backend.call(Tag::Relations(id), "relations.list", json!({"uri": uri})),
                Err(e) => self.toast_err(format!("关联操作失败：{e}")),
            },
            _ => {}
        }
        cx.notify();
    }

    pub fn open_link_modal(&mut self, tab: u64, window: &mut Window, cx: &mut Context<Self>) {
        let to = cx.new(|cx| InputState::new(window, cx).placeholder("目标 URI，如 hippo://resources/doc"));
        let reason = cx.new(|cx| InputState::new(window, cx).placeholder("关联原因（可选）"));
        self.modal = Modal::Link { tab, to, reason };
        cx.notify();
    }

    pub fn render_viewer(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let tab_id = self.tabs[ix].id;
        let TabKind::Viewer(v) = &self.tabs[ix].kind else { return div().into_any_element() };
        let is_dir = v.info.as_ref().is_some_and(|n| n.is_dir);
        let dirty = !is_dir && v.info.is_some() && v.e2.read(cx).value().as_ref() != v.loaded2.as_str();
        let (uri, info, sub, children, relations, msg) = (v.uri.clone(), v.info.clone(), v.sub, v.children.clone(), v.relations.clone(), v.msg.clone());
        let (e0, e1, e2) = (v.e0.clone(), v.e1.clone(), v.e2.clone());
        let meta = match &info {
            Some(n) if n.is_dir => format!("目录 · {} 项 · 更新 {}", children.len(), fmt_time(&n.mod_time)),
            Some(n) => format!("文件 · {} · 更新 {}", fmt_size(n.size), fmt_time(&n.mod_time)),
            None => "加载中…".into(),
        };
        let copy_uri = uri.clone();
        let l2_label = if is_dir { "子项" } else { "L2 正文" };

        let editor = |e: &Entity<EditorState>, readonly: bool| Editor::new(e).bordered(false).p_0().h_full().readonly(readonly).font_family(theme.mono_font_family.clone()).text_size(theme.mono_font_size);
        let body = match sub {
            Sub::L0 => div().size_full().p_4().child(ui::card(Some((0, "")), "L0 摘要", "一句话概括，用于检索与目录浏览", editor(&e0, true), cx)).into_any_element(),
            Sub::L1 => div().size_full().p_4().child(ui::card(Some((1, "")), "L1 概览", "结构与要点，Agent 决策前先读它", editor(&e1, true), cx)).into_any_element(),
            Sub::L2 if is_dir => {
                if children.is_empty() {
                    ui::empty("（空目录）", cx).into_any_element()
                } else {
                    v_flex()
                        .id("viewer-children")
                        .size_full()
                        .overflow_y_scroll()
                        .p_2()
                        .children(children.into_iter().enumerate().map(|(i, n)| {
                            let u = n.uri.clone();
                            h_flex()
                                .id(("child", i))
                                .h(px(30.))
                                .px_2()
                                .gap_2()
                                .items_center()
                                .rounded_md()
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.accent))
                                .child(Icon::new(if n.is_dir { IconName::Folder } else { IconName::FileText }).size_4().text_color(theme.muted_foreground))
                                .child(div().w(px(220.)).truncate().text_sm().child(n.name.clone()))
                                .child(div().flex_1().truncate().text_xs().text_color(theme.muted_foreground).child(n.abstract_.clone()))
                                .child(div().text_xs().text_color(theme.muted_foreground).child(if n.is_dir { String::new() } else { fmt_size(n.size) }))
                                .on_click(cx.listener(move |this, _, w, cx| this.open_viewer(&u, w, cx)))
                        }))
                        .into_any_element()
                }
            }
            Sub::L2 => div().size_full().px_5().py_4().child(editor(&e2, false).line_height(relative(1.6))).into_any_element(),
        };

        let rel_section = v_flex()
            .flex_shrink_0()
            .max_h(px(150.))
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .h(px(30.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(IconName::Link).size_3p5().text_color(theme.muted_foreground))
                    .child(div().flex_1().text_xs().font_weight(FontWeight::SEMIBOLD).child(format!("关联 ({})", relations.len())))
                    .child(Button::new("rel-add").icon(IconName::Plus).ghost().xsmall().tooltip("添加关联").on_click(cx.listener(move |this, _, w, cx| this.open_link_modal(tab_id, w, cx)))),
            )
            .child(
                v_flex().id("viewer-rels").overflow_y_scroll().px_2().pb_2().children(relations.into_iter().enumerate().map(|(i, (to, reason))| {
                    let (to_open, to_rm, from) = (to.clone(), to.clone(), uri.clone());
                    h_flex()
                        .id(("rel", i))
                        .h(px(26.))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.accent))
                        .child(div().truncate().text_sm().child(to))
                        .child(div().flex_1().truncate().text_xs().text_color(theme.muted_foreground).child(reason))
                        .child(Button::new(("rel-rm", i)).icon(IconName::X).ghost().xsmall().tooltip("取消关联").on_click(cx.listener(move |this, _, _, cx| {
                            this.backend.call(Tag::Unlink(tab_id), "relations.unlink", json!({"from_uri": from, "to_uri": to_rm}));
                            cx.notify();
                        })))
                        .on_click(cx.listener(move |this, _, w, cx| this.open_viewer(&to_open, w, cx)))
                })),
            );

        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(Icon::new(if is_dir { IconName::Folder } else { IconName::FileText }).size_4().text_color(if is_dir { crate::theme::accent(theme.mode.is_dark()) } else { theme.muted_foreground }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(ui::uri_text(&uri, cx).text_size(px(13.)))
                            .child(div().truncate().text_xs().text_color(theme.muted_foreground).child(meta)),
                    )
                    .when_some(msg, |d, (err, m)| d.child(div().text_xs().max_w(px(320.)).truncate().text_color(if err { theme.danger } else { theme.success }).child(m)))
                    .child(Button::new("v-copy").icon(IconName::Copy).ghost().small().tooltip("复制 URI").on_click(cx.listener(move |_, _, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy_uri.clone())))))
                    .child(Button::new("v-reload").icon(IconName::RefreshCw).ghost().small().tooltip("重新加载").on_click(cx.listener(move |this, _, _, cx| {
                        this.viewer_reload(tab_id);
                        cx.notify();
                    })))
                    .when(!is_dir, |d| d.child(Button::new("v-save").primary().small().icon(IconName::Save).label(if dirty { "保存 *" } else { "保存" }).disabled(!dirty).on_click(cx.listener(move |this, _, _, cx| this.viewer_save(tab_id, cx))))),
            )
            .child(
                h_flex().h(px(36.)).px_3().gap_1().items_center().flex_shrink_0().children([(Sub::L0, "L0 摘要"), (Sub::L1, "L1 概览"), (Sub::L2, l2_label)].into_iter().enumerate().map(|(i, (s, label))| {
                    ui::toggle(("vsub", i), label, s == sub).on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(v) = this.viewer_mut(tab_id) {
                            v.sub = s;
                        }
                        cx.notify();
                    }))
                })),
            )
            .child(div().flex_1().min_h_0().child(body))
            .child(rel_section)
            .into_any_element()
    }
}
