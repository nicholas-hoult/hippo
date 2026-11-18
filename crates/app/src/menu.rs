//! 右键菜单与键盘交互。
//! 这里的纯函数（菜单项构成、批量关闭哪些标签、键盘选中移动）有单元测试：
//! 写错了在界面上就是"菜单缺项 / 关错标签 / 上下键跳行"，渲染测不到，所以单独抽出来测。

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;

use crate::app::{Confirm, Modal, TabKind, Workbench};
use crate::tree::{Node, ROOT};
use crate::util::parent_uri;

actions!(hippo, [TreeUp, TreeDown, TreeLeft, TreeRight, TreeOpen, TreeDelete, TreeRename]);

/// 树获得焦点时才生效的快捷键（上下选中、左右折叠展开、回车打开、Delete 删除、F2 重命名）
pub fn bind_tree_keys(cx: &mut gpui_kit::App) {
    cx.bind_keys([
        KeyBinding::new("up", TreeUp, Some("Tree")),
        KeyBinding::new("down", TreeDown, Some("Tree")),
        KeyBinding::new("left", TreeLeft, Some("Tree")),
        KeyBinding::new("right", TreeRight, Some("Tree")),
        KeyBinding::new("enter", TreeOpen, Some("Tree")),
        KeyBinding::new("delete", TreeDelete, Some("Tree")),
        KeyBinding::new("backspace", TreeDelete, Some("Tree")),
        KeyBinding::new("f2", TreeRename, Some("Tree")),
    ]);
}

/// 菜单动作。渲染层把它映射成文字、图标和对 Workbench 的调用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Open,
    NewDir,
    ImportHere,
    Refresh,
    CopyUri,
    CopyAbstract,
    Rename,
    Delete,
    CloseTab,
    CloseOthers,
    CloseRight,
    SearchWithin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Item(Act),
    Sep,
}

/// 目录树节点的右键菜单
pub fn tree_entries(node: &Node) -> Vec<Entry> {
    use Act::*;
    use Entry::*;
    if node.is_dir {
        vec![Item(NewDir), Item(ImportHere), Item(Refresh), Sep, Item(CopyUri), Sep, Item(Rename), Item(Delete)]
    } else {
        let mut v = vec![Item(Open), Sep, Item(CopyUri)];
        if !node.abstract_.trim().is_empty() {
            v.push(Item(CopyAbstract));
        }
        v.extend([Sep, Item(Rename), Item(Delete)]);
        v
    }
}

/// 目录树空白处的右键菜单
pub fn blank_entries() -> Vec<Entry> {
    vec![Entry::Item(Act::NewDir), Entry::Item(Act::ImportHere), Entry::Item(Act::Refresh)]
}

/// 标签页右键菜单：`has_uri` 为 true 时（查看器标签）才有"复制 URI"
pub fn tab_entries(ix: usize, len: usize, has_uri: bool) -> Vec<Entry> {
    use Act::*;
    use Entry::*;
    let mut v = vec![Item(CloseTab)];
    if len > 1 {
        v.push(Item(CloseOthers));
    }
    if ix + 1 < len {
        v.push(Item(CloseRight));
    }
    if has_uri {
        v.extend([Sep, Item(CopyUri)]);
    }
    v
}

/// 检索结果行的右键菜单
pub fn search_entries() -> Vec<Entry> {
    vec![Entry::Item(Act::Open), Entry::Item(Act::CopyUri), Entry::Sep, Entry::Item(Act::SearchWithin)]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseKind {
    Others,
    Right,
}

/// 要关闭的标签下标（升序）。`ix` 是右键点中的那个标签，它自己不在结果里。
pub fn tabs_to_close(kind: CloseKind, ix: usize, len: usize) -> Vec<usize> {
    if ix >= len {
        return vec![];
    }
    match kind {
        CloseKind::Others => (0..len).filter(|&i| i != ix).collect(),
        CloseKind::Right => (ix + 1..len).collect(),
    }
}

/// 键盘上下键：在可见行 `uris` 里从 `current` 移动 `delta` 行，返回新下标；
/// 没有选中时向下从第一行开始、向上从最后一行开始；到头不回绕。
pub fn step_selection(uris: &[String], current: Option<&str>, delta: i32) -> Option<usize> {
    if uris.is_empty() {
        return None;
    }
    let last = uris.len() - 1;
    let pos = current.and_then(|c| uris.iter().position(|u| u == c));
    Some(match pos {
        Some(p) => (p as i64 + delta as i64).clamp(0, last as i64) as usize,
        None if delta < 0 => last,
        None => 0,
    })
}

/// Ctrl+Tab 切标签：从 `active` 走 `delta` 个，首尾回绕；少于两个标签时不切换。
pub fn cycle_tab(active: usize, count: usize, delta: i32) -> Option<usize> {
    if count < 2 {
        return None;
    }
    Some((active as i64 + delta as i64).rem_euclid(count as i64) as usize)
}

// ---------- 渲染：把 Entry 变成 gpui-kit 的菜单项 ----------
fn label(a: Act) -> &'static str {
    match a {
        Act::Open => "打开",
        Act::NewDir => "新建目录",
        Act::ImportHere => "导入到此处…",
        Act::Refresh => "刷新",
        Act::CopyUri => "复制 URI",
        Act::CopyAbstract => "复制 L0 摘要",
        Act::Rename => "重命名 / 移动…",
        Act::Delete => "删除…",
        Act::CloseTab => "关闭",
        Act::CloseOthers => "关闭其他",
        Act::CloseRight => "关闭右侧",
        Act::SearchWithin => "在所在目录内检索",
    }
}

fn icon(a: Act) -> IconName {
    match a {
        Act::Open => IconName::ExternalLink,
        Act::NewDir => IconName::FolderPlus,
        Act::ImportHere => IconName::Upload,
        Act::Refresh => IconName::RefreshCw,
        Act::CopyUri | Act::CopyAbstract => IconName::Copy,
        Act::Rename => IconName::Pencil,
        Act::Delete => IconName::Trash,
        Act::CloseTab | Act::CloseOthers | Act::CloseRight => IconName::X,
        Act::SearchWithin => IconName::Search,
    }
}

pub type Dispatch = Rc<dyn Fn(Act, &mut Window, &mut App)>;

/// 菜单项点击 → 回到 Workbench 上执行 `f`
pub fn dispatcher(host: Entity<Workbench>, f: impl Fn(&mut Workbench, Act, &mut Window, &mut Context<Workbench>) + 'static) -> Dispatch {
    let f = Rc::new(f);
    Rc::new(move |act, window, cx| {
        let f = f.clone();
        host.update(cx, |this, cx| f(this, act, window, cx));
    })
}

pub fn build_menu(mut menu: PopupMenu, entries: &[Entry], on: &Dispatch) -> PopupMenu {
    for e in entries {
        menu = match e {
            Entry::Sep => menu.separator(),
            Entry::Item(a) => {
                let (a, on) = (*a, on.clone());
                menu.item(PopupMenuItem::new(label(a)).icon(icon(a)).on_click(move |_, w, cx| on(a, w, cx)))
            }
        };
    }
    menu
}

/// 给 `.context_menu(..)` 用的构建闭包
pub fn menu_builder(entries: Vec<Entry>, on: Dispatch) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| build_menu(menu, &entries, &on)
}

// ---------- 动作 ----------
impl Workbench {
    pub fn copy_text(&mut self, text: String, what: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.toast_ok(format!("已复制{what}"));
        cx.notify();
    }

    fn dir_or_parent(node: &Node) -> String {
        if node.is_dir { node.uri.clone() } else { parent_uri(&node.uri).unwrap_or_else(|| "hippo://resources".into()) }
    }

    pub fn confirm_remove(&mut self, uri: String, cx: &mut Context<Self>) {
        self.modal = Modal::Confirm { text: format!("确定删除 {uri} ？目录会连同内容一起删除，且无法恢复。"), action: Confirm::Rm(uri) };
        cx.notify();
    }

    /// 目录树节点菜单
    pub fn tree_act(&mut self, act: Act, node: &Node, window: &mut Window, cx: &mut Context<Self>) {
        match act {
            Act::Open => {
                self.tree.selected = Some(node.uri.clone());
                self.open_viewer(&node.uri, window, cx);
            }
            Act::NewDir => self.open_new_dir(Self::dir_or_parent(node), window, cx),
            Act::ImportHere => self.open_import_at(&Self::dir_or_parent(node), window, cx),
            Act::Refresh => {
                self.tree_reload_dir(&Self::dir_or_parent(node));
                cx.notify();
            }
            Act::CopyUri => self.copy_text(node.uri.clone(), " URI", cx),
            Act::CopyAbstract => self.copy_text(node.abstract_.clone(), " L0 摘要", cx),
            Act::Rename => self.open_move(node.uri.clone(), window, cx),
            Act::Delete => self.confirm_remove(node.uri.clone(), cx),
            Act::CloseTab | Act::CloseOthers | Act::CloseRight | Act::SearchWithin => {}
        }
    }

    /// 目录树空白处菜单：作用于 hippo://resources
    pub fn blank_act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        match act {
            Act::NewDir => self.open_new_dir("hippo://resources".into(), window, cx),
            Act::ImportHere => self.open_import_at("hippo://resources", window, cx),
            Act::Refresh => {
                self.tree_refresh();
                cx.notify();
            }
            _ => {}
        }
    }

    /// 标签页菜单（按标签 id 定位，避免下标在菜单打开期间变化）
    pub fn tab_act(&mut self, act: Act, tab_id: u64, cx: &mut Context<Self>) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == tab_id) else { return };
        match act {
            Act::CloseTab => self.close_tab(ix, false, cx),
            Act::CloseOthers => self.close_many(CloseKind::Others, tab_id, cx),
            Act::CloseRight => self.close_many(CloseKind::Right, tab_id, cx),
            Act::CopyUri => {
                if let TabKind::Viewer(v) = &self.tabs[ix].kind {
                    let u = v.uri.clone();
                    self.copy_text(u, " URI", cx);
                }
            }
            _ => {}
        }
    }

    /// 批量关闭：有未保存修改的查看器保留并提示，不丢数据
    fn close_many(&mut self, kind: CloseKind, pivot_id: u64, cx: &mut Context<Self>) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == pivot_id) else { return };
        let mut kept_dirty = 0;
        for i in tabs_to_close(kind, ix, self.tabs.len()).into_iter().rev() {
            if self.viewer_dirty(i, cx) {
                kept_dirty += 1;
            } else {
                self.tabs.remove(i);
            }
        }
        self.active = self.tabs.iter().position(|t| t.id == pivot_id).unwrap_or(0);
        if kept_dirty > 0 {
            self.toast_err(format!("有 {kept_dirty} 个标签含未保存修改，已保留"));
        }
        cx.notify();
    }

    /// 检索结果行菜单
    pub fn search_act(&mut self, act: Act, uri: &str, window: &mut Window, cx: &mut Context<Self>) {
        match act {
            Act::Open => self.open_viewer(uri, window, cx),
            Act::CopyUri => self.copy_text(uri.to_string(), " URI", cx),
            Act::SearchWithin => {
                let scope = match self.tree.find(uri) {
                    Some(n) if n.is_dir => n.uri.clone(),
                    _ => parent_uri(uri).filter(|p| p != ROOT).unwrap_or_else(|| uri.to_string()),
                };
                if let Some(input) = self.search_mut().map(|s| s.scope.clone()) {
                    input.update(cx, |e, cx| e.set_value(scope, window, cx));
                }
                self.run_search(cx);
                cx.notify();
            }
            _ => {}
        }
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab：循环切换标签
    pub fn cycle_tab(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = cycle_tab(self.active, self.tabs.len(), delta) {
            self.active = i;
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    // ---------- 键盘：目录树 ----------
    fn tree_selected_node(&self) -> Option<Node> {
        self.tree.selected.as_deref().and_then(|u| self.tree.find(u)).cloned()
    }

    pub fn tree_key_step(&mut self, delta: i32, cx: &mut Context<Self>) {
        let uris: Vec<String> = crate::tree::flatten(&self.tree).into_iter().map(|r| r.node.uri).collect();
        if let Some(i) = step_selection(&uris, self.tree.selected.as_deref(), delta) {
            self.tree.selected = Some(uris[i].clone());
            // 向下走时选中行贴底，向上走时贴顶；已在视野内则不滚动
            let strategy = if delta < 0 { ScrollStrategy::Top } else { ScrollStrategy::Bottom };
            self.tree_scroll.scroll_to_item(i, strategy);
            cx.notify();
        }
    }

    /// 右键展开、左键折叠（只对目录）
    pub fn tree_key_fold(&mut self, expand: bool, cx: &mut Context<Self>) {
        if let Some(n) = self.tree_selected_node()
            && n.is_dir
            && self.tree.expanded.contains(&n.uri) != expand
        {
            self.tree_toggle(&n);
            cx.notify();
        }
    }

    pub fn tree_key_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(n) = self.tree_selected_node() {
            if n.is_dir {
                self.tree_toggle(&n);
            }
            self.open_viewer(&n.uri, window, cx);
        }
    }

    pub fn tree_key_delete(&mut self, cx: &mut Context<Self>) {
        if let Some(u) = self.tree.selected.clone() {
            self.confirm_remove(u, cx);
        }
    }

    pub fn tree_key_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(u) = self.tree.selected.clone() {
            self.open_move(u, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Act::*;
    use super::Entry::*;
    use super::*;

    fn node(is_dir: bool, abs: &str) -> Node {
        Node { uri: "hippo://resources/x".into(), name: "x".into(), is_dir, size: 0, mod_time: String::new(), abstract_: abs.into() }
    }

    #[core::prelude::v1::test]
    fn dir_menu_has_create_import_refresh_copy_rename_delete() {
        let e = tree_entries(&node(true, ""));
        assert_eq!(e, [Item(NewDir), Item(ImportHere), Item(Refresh), Sep, Item(CopyUri), Sep, Item(Rename), Item(Delete)]);
    }

    #[core::prelude::v1::test]
    fn file_menu_offers_copy_abstract_only_when_present() {
        assert!(tree_entries(&node(false, "摘要")).contains(&Item(CopyAbstract)));
        assert!(!tree_entries(&node(false, "  ")).contains(&Item(CopyAbstract)));
        assert_eq!(tree_entries(&node(false, ""))[0], Item(Open));
    }

    #[core::prelude::v1::test]
    fn tab_menu_hides_impossible_items() {
        assert_eq!(tab_entries(0, 1, false), [Item(CloseTab)]);
        assert_eq!(tab_entries(2, 3, true), [Item(CloseTab), Item(CloseOthers), Sep, Item(CopyUri)]);
        assert_eq!(tab_entries(0, 3, false), [Item(CloseTab), Item(CloseOthers), Item(CloseRight)]);
    }

    #[core::prelude::v1::test]
    fn close_others_and_right() {
        assert_eq!(tabs_to_close(CloseKind::Others, 1, 4), [0, 2, 3]);
        assert_eq!(tabs_to_close(CloseKind::Right, 1, 4), [2, 3]);
        assert_eq!(tabs_to_close(CloseKind::Right, 3, 4), Vec::<usize>::new());
        assert_eq!(tabs_to_close(CloseKind::Others, 0, 1), Vec::<usize>::new());
        // 越界的下标不应 panic，也不关任何东西
        assert_eq!(tabs_to_close(CloseKind::Right, 9, 4), Vec::<usize>::new());
    }

    #[core::prelude::v1::test]
    fn step_selection_moves_without_wrapping() {
        let u: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(step_selection(&u, Some("a"), 1), Some(1));
        assert_eq!(step_selection(&u, Some("c"), 1), Some(2));
        assert_eq!(step_selection(&u, Some("a"), -1), Some(0));
        assert_eq!(step_selection(&u, None, 1), Some(0));
        assert_eq!(step_selection(&u, None, -1), Some(2));
        assert_eq!(step_selection(&u, Some("不存在"), 1), Some(0));
        assert_eq!(step_selection(&[], Some("a"), 1), None);
    }

    #[core::prelude::v1::test]
    fn cycle_tab_wraps_around_both_ways() {
        assert_eq!(cycle_tab(0, 3, 1), Some(1));
        assert_eq!(cycle_tab(2, 3, 1), Some(0));
        assert_eq!(cycle_tab(0, 3, -1), Some(2));
        assert_eq!(cycle_tab(1, 3, -1), Some(0));
        // 只有一个或没有标签时不切换
        assert_eq!(cycle_tab(0, 1, 1), None);
        assert_eq!(cycle_tab(0, 0, 1), None);
    }
}
