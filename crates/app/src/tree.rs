//! 左侧 hippo:// 目录树：懒加载展开、扁平化、行内操作（新建目录 / 移动 / 删除）。
//! `flatten` 是纯函数（有单元测试），渲染只拿它的结果。

use std::collections::{HashMap, HashSet};

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    menu::ContextMenuExt as _,
    *,
};
use gpui_kit::assets::IconName;
use gpui_kit::{prelude::FluentBuilder, *};
use serde_json::{Value, json};

use crate::app::{Workbench, Confirm, Modal};
use crate::ui;
use crate::util::{fmt_size, fmt_time, jstr, ju64};
use crate::worker::Tag;

pub const ROOT: &str = "hippo://";

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub uri: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mod_time: String,
    pub abstract_: String,
}

impl Node {
    /// 解析 fs.ls / fs.stat 返回的单个节点
    pub fn from_json(v: &Value) -> Option<Node> {
        let uri = jstr(v, "uri");
        if uri.is_empty() {
            return None;
        }
        Some(Node {
            name: v.get("name").and_then(|x| x.as_str()).map(String::from).unwrap_or_else(|| crate::util::base_name(&uri)),
            is_dir: v.get("is_dir").and_then(|x| x.as_bool()).unwrap_or(false),
            size: ju64(v, "size"),
            mod_time: jstr(v, "mod_time"),
            abstract_: jstr(v, "abstract"),
            uri,
        })
    }
}

#[derive(Default)]
pub struct TreeState {
    pub children: HashMap<String, Vec<Node>>,
    pub expanded: HashSet<String>,
    pub loading: HashSet<String>,
    pub selected: Option<String>,
    pub hover: Option<String>,
    pub error: Option<String>,
}

impl TreeState {
    /// 目录在前，其次按名字（忽略大小写）
    pub fn set_children(&mut self, parent: &str, mut nodes: Vec<Node>) {
        nodes.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        self.children.insert(parent.to_string(), nodes);
    }

    pub fn find(&self, uri: &str) -> Option<&Node> {
        self.children.values().flatten().find(|n| n.uri == uri)
    }
}

#[derive(Clone, Debug)]
pub struct Row {
    pub node: Node,
    pub depth: usize,
    pub expanded: bool,
    pub loading: bool,
}

/// 把已加载的目录按展开状态摊平成一列行
pub fn flatten(t: &TreeState) -> Vec<Row> {
    fn walk(t: &TreeState, parent: &str, depth: usize, out: &mut Vec<Row>) {
        let Some(kids) = t.children.get(parent) else { return };
        for n in kids {
            let expanded = n.is_dir && t.expanded.contains(&n.uri);
            out.push(Row { node: n.clone(), depth, expanded, loading: t.loading.contains(&n.uri) });
            if expanded {
                walk(t, &n.uri, depth + 1, out);
            }
        }
    }
    let mut out = vec![];
    walk(t, ROOT, 0, &mut out);
    out
}

// ---------- 数据操作 ----------
impl Workbench {
    pub fn tree_load(&mut self, uri: &str) {
        self.tree.loading.insert(uri.to_string());
        self.backend.call(Tag::Ls(uri.to_string()), "fs.ls", json!({"uri": uri}));
    }

    /// 重新加载根和所有已展开的目录
    pub fn tree_refresh(&mut self) {
        self.tree.error = None;
        let mut uris: Vec<String> = vec![ROOT.to_string()];
        uris.extend(self.tree.expanded.iter().cloned());
        for u in uris {
            self.tree_load(&u);
        }
        self.request_status();
    }

    pub fn tree_toggle(&mut self, node: &Node) {
        if !node.is_dir {
            return;
        }
        if self.tree.expanded.remove(&node.uri) {
            return;
        }
        self.tree.expanded.insert(node.uri.clone());
        if !self.tree.children.contains_key(&node.uri) {
            self.tree_load(&node.uri);
        }
    }

    pub fn on_ls(&mut self, uri: &str, res: Result<Value, String>) {
        self.tree.loading.remove(uri);
        match res {
            Ok(v) => {
                let nodes: Vec<Node> = v.as_array().map(|a| a.iter().filter_map(Node::from_json).collect()).unwrap_or_default();
                self.tree.set_children(uri, nodes);
            }
            Err(e) => self.tree.error = Some(format!("{uri}：{e}")),
        }
    }

    /// 变更后刷新某目录并保持展开
    pub fn tree_reload_dir(&mut self, uri: &str) {
        if uri != ROOT {
            self.tree.expanded.insert(uri.to_string());
        }
        self.tree_load(uri);
    }

    pub fn on_tree_mutation(&mut self, op: &str, res: Result<Value, String>, affected: &[String]) {
        match res {
            Ok(_) => {
                self.toast_ok(format!("{op}成功"));
                for p in affected {
                    self.tree_reload_dir(p);
                }
                self.request_status();
            }
            Err(e) => self.toast_err(format!("{op}失败：{e}")),
        }
    }
}

// ---------- 渲染 ----------
impl Workbench {
    pub fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let rows = flatten(&self.tree);
        let n = rows.len();
        let sel = self.tree.selected.clone();
        let preview = self.tree.hover.clone().or(sel.clone()).and_then(|u| self.tree.find(&u).cloned());
        // 新建目录的位置：选中的目录，选中文件则取其父目录，没选就放 resources
        let new_parent = match &sel {
            Some(u) if self.tree.find(u).is_some_and(|n| n.is_dir) => u.clone(),
            Some(u) => crate::util::parent_uri(u).unwrap_or_else(|| "hippo://resources".into()),
            None => "hippo://resources".into(),
        };
        let accent = crate::theme::accent(theme.mode.is_dark());
        v_flex()
            .key_context("Tree")
            .track_focus(&self.tree_focus)
            .on_action(cx.listener(|this, _: &crate::menu::TreeUp, _, cx| this.tree_key_step(-1, cx)))
            .on_action(cx.listener(|this, _: &crate::menu::TreeDown, _, cx| this.tree_key_step(1, cx)))
            .on_action(cx.listener(|this, _: &crate::menu::TreeLeft, _, cx| this.tree_key_fold(false, cx)))
            .on_action(cx.listener(|this, _: &crate::menu::TreeRight, _, cx| this.tree_key_fold(true, cx)))
            .on_action(cx.listener(|this, _: &crate::menu::TreeOpen, w, cx| this.tree_key_open(w, cx)))
            .on_action(cx.listener(|this, _: &crate::menu::TreeDelete, _, cx| this.tree_key_delete(cx)))
            .on_action(cx.listener(|this, _: &crate::menu::TreeRename, w, cx| this.tree_key_rename(w, cx)))
            .size_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .h(px(38.))
                    .px_3()
                    .gap_1()
                    .items_center()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(Icon::new(IconName::FolderTree).size_3p5().text_color(accent))
                    .child(div().flex_1().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child("hippo://"))
                    .child(Button::new("tree-mkdir").icon(IconName::FolderPlus).ghost().xsmall().tooltip("新建目录").on_click(cx.listener(move |this, _, w, cx| this.open_new_dir(new_parent.clone(), w, cx))))
                    .child(Button::new("tree-import").icon(IconName::Upload).ghost().xsmall().tooltip("导入资源").on_click(cx.listener(|this, _, w, cx| this.open_import(w, cx))))
                    .child(Button::new("tree-refresh").icon(IconName::RefreshCw).ghost().xsmall().tooltip("刷新目录树 (cmd-r)").on_click(cx.listener(|this, _, _, cx| {
                        this.tree_refresh();
                        cx.notify();
                    }))),
            )
            .child(if n == 0 {
                match (&self.tree.error, self.tree.loading.contains(ROOT) || !self.tree.children.contains_key(ROOT)) {
                    (Some(e), _) => div().flex_1().p_3().text_xs().text_color(theme.danger).child(e.clone()).into_any_element(),
                    (None, true) => ui::skeleton_rows(8, cx).flex_1().into_any_element(),
                    _ => div()
                        .flex_1()
                        .child(ui::empty_state(IconName::FolderOpen, "还没有任何内容", "导入文件、目录或 URL，生成 L0 / L1 摘要并建立索引。", cx).child(
                            Button::new("tree-empty-import").primary().small().icon(IconName::Upload).label("导入资源").on_click(cx.listener(|this, _, w, cx| this.open_import(w, cx))),
                        ))
                        .into_any_element(),
                }
            } else {
                div()
                    .id("tree-body")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(uniform_list("tree", n, cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| range.map(|i| this.render_tree_row(i, &rows[i], cx)).collect::<Vec<_>>())).track_scroll(&self.tree_scroll).flex_1().px_1())
                    .context_menu(crate::menu::menu_builder(crate::menu::blank_entries(), crate::menu::dispatcher(cx.entity(), |this, act, w, cx| this.blank_act(act, w, cx))))
                    .into_any_element()
            })
            .child(self.render_tree_preview(preview, cx))
    }

    /// 悬停 / 选中节点的 L0 摘要
    fn render_tree_preview(&self, node: Option<Node>, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        v_flex()
            .h(px(112.))
            .flex_shrink_0()
            .gap_1()
            .p_3()
            .border_t_1()
            .border_color(theme.border)
            .overflow_hidden()
            .child(match node {
                Some(n) => {
                    let meta = if n.is_dir { "目录".to_string() } else { format!("{} · {}", fmt_size(n.size), fmt_time(&n.mod_time)) };
                    let abs = if n.abstract_.is_empty() { "（无摘要）".to_string() } else { n.abstract_.clone() };
                    v_flex()
                        .gap_1()
                        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).truncate().child(n.uri.clone()))
                        .child(div().text_xs().text_color(theme.muted_foreground).child(meta))
                        .child(div().text_xs().text_color(theme.muted_foreground).line_clamp(3).child(abs))
                        .into_any_element()
                }
                None => div().text_xs().text_color(theme.muted_foreground).child("悬停节点查看 L0 摘要").into_any_element(),
            })
    }

    fn render_tree_row(&mut self, i: usize, r: &Row, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let group = SharedString::from(format!("trow-{i}"));
        let node = r.node.clone();
        let selected = self.tree.selected.as_deref() == Some(node.uri.as_str());
        let icon = if r.node.is_dir {
            if r.expanded { IconName::FolderOpen } else { IconName::Folder }
        } else {
            IconName::FileText
        };
        let (n_toggle, n_click, n_hover, n_menu) = (node.clone(), node.clone(), node.clone(), node.clone());
        let (u_new, u_mv, u_rm) = (node.uri.clone(), node.uri.clone(), node.uri.clone());
        let accent = crate::theme::accent(theme.mode.is_dark());
        let guides = (0..r.depth).map(|d| div().absolute().left(px(12. + d as f32 * 14.)).top_0().bottom_0().w(px(1.)).bg(theme.border.opacity(0.7)));
        h_flex()
            .id(("tree-row", i))
            .group(group.clone())
            .relative()
            .h(px(26.))
            .mx_1()
            .pl(px(4. + r.depth as f32 * 14.))
            .pr_1()
            .gap_1()
            .items_center()
            .rounded(px(4.))
            .cursor_pointer()
            .when(selected, |d| d.bg(accent.opacity(0.14)))
            .when(!selected, |d| d.hover(|s| s.bg(theme.muted.opacity(0.45))))
            .children(guides)
            .when(selected, |d| d.child(div().absolute().left_0().top(px(4.)).bottom(px(4.)).w(px(2.)).rounded_full().bg(accent)))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.tree.hover = Some(n_hover.uri.clone());
                } else if this.tree.hover.as_deref() == Some(n_hover.uri.as_str()) {
                    this.tree.hover = None;
                }
                cx.notify();
            }))
            .child(div().w(px(16.)).flex_shrink_0().when(r.node.is_dir, |d| {
                d.child(
                    Button::new(("tree-tog", i))
                        .icon(if r.loading {
                            IconName::LoaderCircle
                        } else if r.expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.tree_toggle(&n_toggle);
                            cx.notify();
                        })),
                )
            }))
            .child(Icon::new(icon).size_3p5().text_color(if r.node.is_dir { accent } else { theme.muted_foreground }))
            .child(div().flex_1().truncate().text_size(px(13.)).child(r.node.name.clone()))
            .child(
                h_flex()
                    .gap_0p5()
                    .invisible()
                    .group_hover(group, |s| s.visible())
                    .when(r.node.is_dir, |d| d.child(Button::new(("tree-new", i)).icon(IconName::FolderPlus).ghost().xsmall().tooltip("在此新建目录").on_click(cx.listener(move |this, _, w, cx| this.open_new_dir(u_new.clone(), w, cx)))))
                    .child(Button::new(("tree-mv", i)).icon(IconName::Pencil).ghost().xsmall().tooltip("重命名 / 移动").on_click(cx.listener(move |this, _, w, cx| this.open_move(u_mv.clone(), w, cx))))
                    .child(Button::new(("tree-rm", i)).icon(IconName::Trash).ghost().xsmall().tooltip("删除").on_click(cx.listener(move |this, _, _, cx| {
                        this.modal = Modal::Confirm { text: format!("确定删除 {u_rm} ？目录会连同内容一起删除，且无法恢复。"), action: Confirm::Rm(u_rm.clone()) };
                        cx.notify();
                    }))),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.tree_focus.focus(window, cx);
                this.tree.selected = Some(n_click.uri.clone());
                if n_click.is_dir {
                    this.tree_toggle(&n_click);
                }
                this.open_viewer(&n_click.uri, window, cx);
            }))
            .context_menu(crate::menu::menu_builder(crate::menu::tree_entries(&node), crate::menu::dispatcher(cx.entity(), move |this, act, w, cx| this.tree_act(act, &n_menu, w, cx))))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(uri: &str, is_dir: bool) -> Node {
        Node { uri: uri.into(), name: crate::util::base_name(uri), is_dir, size: 0, mod_time: String::new(), abstract_: String::new() }
    }

    fn sample() -> TreeState {
        let mut t = TreeState::default();
        t.set_children(ROOT, vec![node("hippo://user", true), node("hippo://resources", true)]);
        t.set_children("hippo://resources", vec![node("hippo://resources/b.md", false), node("hippo://resources/A", true), node("hippo://resources/a.md", false)]);
        t
    }

    #[core::prelude::v1::test]
    fn collapsed_shows_only_top_level_sorted() {
        let rows = flatten(&sample());
        let names: Vec<_> = rows.iter().map(|r| r.node.name.as_str()).collect();
        assert_eq!(names, ["resources", "user"]);
        assert!(rows.iter().all(|r| r.depth == 0 && !r.expanded));
    }

    #[core::prelude::v1::test]
    fn expanded_inserts_children_dirs_first() {
        let mut t = sample();
        t.expanded.insert("hippo://resources".into());
        let rows = flatten(&t);
        let got: Vec<_> = rows.iter().map(|r| (r.node.name.as_str(), r.depth)).collect();
        assert_eq!(got, [("resources", 0), ("A", 1), ("a.md", 1), ("b.md", 1), ("user", 0)]);
    }

    #[core::prelude::v1::test]
    fn expanded_but_unloaded_dir_adds_no_rows() {
        let mut t = sample();
        t.expanded.insert("hippo://user".into());
        t.loading.insert("hippo://user".into());
        let rows = flatten(&t);
        assert_eq!(rows.len(), 2);
        assert!(rows[1].loading);
    }

    #[core::prelude::v1::test]
    fn node_from_json_parses_ls_item() {
        let v = json!({"uri": "hippo://resources/x.md", "name": "x.md", "is_dir": false, "size": 12, "mod_time": "2026-01-01T00:00:00Z", "abstract": "摘要"});
        let n = Node::from_json(&v).unwrap();
        assert_eq!((n.name.as_str(), n.size, n.is_dir, n.abstract_.as_str()), ("x.md", 12, false, "摘要"));
        assert!(Node::from_json(&json!({})).is_none());
    }
}
