//! 主视图：左侧资源管理器 · 右侧多标签页 · 底部状态栏 · 弹层。
//! 各页签的状态与渲染在对应模块里（tree / viewer / search / session / memory / admin / import）。

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    input::{EditorState, InputState},
    menu::ContextMenuExt as _,
    *,
};
use gpui_kit::assets::IconName;
use gpui_kit::{prelude::FluentBuilder, *};
use serde_json::{Value, json};

use crate::admin::AdminTab;
use crate::import::ImportForm;
use crate::memory::MemoryTab;
use crate::search::SearchTab;
use crate::session::SessionTab;
use crate::tree::{ROOT, TreeState};
use crate::ui;
use crate::util::parent_uri;
use crate::viewer::ViewerTab;
use crate::worker::{Backend, Event, Tag};

actions!(hippo, [FocusSearch, RefreshTree, CloseTab, CloseModal, NextTab, PrevTab]);

pub fn bind_keys(cx: &mut gpui_kit::App) {
    crate::menu::bind_tree_keys(cx);
    cx.bind_keys([
        KeyBinding::new("cmd-k", FocusSearch, None),
        KeyBinding::new("cmd-r", RefreshTree, None),
        KeyBinding::new("cmd-w", CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        KeyBinding::new("escape", CloseModal, None),
    ]);
}

pub enum TabKind {
    Viewer(ViewerTab),
    Search(SearchTab),
    Session(SessionTab),
    Memory(MemoryTab),
    Admin(AdminTab),
}

pub struct Tab {
    pub id: u64,
    pub kind: TabKind,
}

pub enum Confirm {
    Rm(String),
    DelSession(String),
    CloseTab(u64),
    Reindex,
}

pub enum Modal {
    None,
    NewDir { parent: String, input: Entity<InputState> },
    Move { from: String, input: Entity<InputState> },
    Confirm { text: String, action: Confirm },
    Link { tab: u64, to: Entity<InputState>, reason: Entity<InputState> },
    Import(Box<ImportForm>),
}

/// 正在轮询的后台任务（会话 commit）
pub struct Watch {
    pub task_id: String,
    pub session: String,
}

pub enum EngineState {
    Loading,
    Ready,
    Failed(String),
}

struct Toast {
    text: String,
    err: bool,
    at: Instant,
}

pub struct Workbench {
    pub backend: Backend,
    rx: Receiver<Event>,
    pub engine: EngineState,
    pub tree: TreeState,
    pub tabs: Vec<Tab>,
    pub active: usize,
    next_id: u64,
    pub modal: Modal,
    toast: Option<Toast>,
    pub status: Option<Value>,
    pub watches: Vec<Watch>,
    last_poll: Instant,
    dark: bool,
    /// 工作台根节点的焦点：切标签后输入框会消失，把焦点收回根节点，全局快捷键才继续可用
    pub focus: FocusHandle,
    /// 目录树的焦点：树获得焦点时上下键 / 回车 / Delete / F2 才生效
    pub tree_focus: FocusHandle,
    /// 目录树列表的滚动句柄：键盘移动选中项时用它把选中行滚进视野
    pub tree_scroll: UniformListScrollHandle,
    _poll: Task<()>,
}

impl Workbench {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dark = true;
        crate::theme::apply(true, cx);
        let (tx, rx) = channel();
        let backend = Backend::new(tx);
        backend.open_engine();
        // 每 30ms 排空一次后台事件；UI 线程只做这件事
        let poll = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(30)).await;
                if this.update_in(cx, |this, window, cx| this.drain(window, cx)).is_err() {
                    break;
                }
            }
        });
        Self {
            backend,
            rx,
            engine: EngineState::Loading,
            tree: TreeState::default(),
            tabs: vec![],
            active: 0,
            next_id: 1,
            modal: Modal::None,
            toast: None,
            status: None,
            watches: vec![],
            last_poll: Instant::now(),
            dark,
            focus: cx.focus_handle(),
            tree_focus: cx.focus_handle(),
            tree_scroll: UniformListScrollHandle::new(),
            _poll: poll,
        }
    }

    // ---------- 通用 ----------
    pub fn push_tab(&mut self, kind: TabKind) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.push(Tab { id, kind });
        self.active = self.tabs.len() - 1;
        id
    }

    pub fn toast_ok(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast { text: text.into(), err: false, at: Instant::now() });
    }

    pub fn toast_err(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast { text: text.into(), err: true, at: Instant::now() });
    }

    pub fn request_status(&self) {
        self.backend.call(Tag::Status, "system.status", json!({}));
    }

    pub(crate) fn viewer_dirty(&self, ix: usize, cx: &App) -> bool {
        match self.tabs.get(ix).map(|t| &t.kind) {
            Some(TabKind::Viewer(v)) => v.info.as_ref().is_some_and(|n| !n.is_dir) && v.e2.read(cx).value().as_ref() != v.loaded2.as_str(),
            _ => false,
        }
    }

    /// 关闭标签；有未保存修改的查看器先确认
    pub fn close_tab(&mut self, ix: usize, force: bool, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        if !force && self.viewer_dirty(ix, cx) {
            self.modal = Modal::Confirm { text: "该标签有未保存的修改，确定关闭并丢弃吗？".into(), action: Confirm::CloseTab(self.tabs[ix].id) };
            cx.notify();
            return;
        }
        self.tabs.remove(ix);
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        cx.notify();
    }

    pub fn close_tab_id(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.id == id) {
            self.close_tab(ix, true, cx);
        }
    }

    // ---------- 事件 ----------
    fn drain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut dirty = false;
        while let Ok(ev) = self.rx.try_recv() {
            dirty = true;
            self.handle(ev, window, cx);
        }
        if !self.watches.is_empty() && self.last_poll.elapsed() > Duration::from_millis(600) {
            self.last_poll = Instant::now();
            for w in &self.watches {
                self.backend.call(Tag::TaskPoll(w.task_id.clone()), "tasks.get", json!({"task_id": w.task_id}));
            }
        }
        if self.toast.as_ref().is_some_and(|t| t.at.elapsed() > Duration::from_secs(6)) {
            self.toast = None;
            dirty = true;
        }
        if dirty {
            cx.notify();
        }
    }

    fn handle(&mut self, ev: Event, window: &mut Window, cx: &mut Context<Self>) {
        let (tag, res) = match ev {
            Event::Engine(Ok(e)) => {
                self.backend.set_engine(e);
                self.engine = EngineState::Ready;
                self.tree_refresh();
                return;
            }
            Event::Engine(Err(e)) => {
                self.engine = EngineState::Failed(e);
                return;
            }
            Event::Reply(tag, res) => (tag, res),
        };
        let parent_of = |u: &str| parent_uri(u).unwrap_or_else(|| ROOT.to_string());
        match tag.clone() {
            Tag::Ls(u) => self.on_ls(&u, res),
            Tag::Mkdir(u) => self.on_tree_mutation("新建目录", res, &[parent_of(&u)]),
            Tag::Rm(u) => {
                if res.is_ok() {
                    let ids: Vec<u64> = self.tabs.iter().filter(|t| matches!(&t.kind, TabKind::Viewer(v) if crate::util::is_under(&v.uri, &u))).map(|t| t.id).collect();
                    for id in ids {
                        self.close_tab_id(id, cx);
                    }
                    self.tree.expanded.retain(|e| !crate::util::is_under(e, &u));
                }
                self.on_tree_mutation("删除", res, &[parent_of(&u)]);
            }
            Tag::Mv { from, to } => self.on_tree_mutation("移动", res, &[parent_of(&from), parent_of(&to)]),
            Tag::Stat(_) | Tag::Abstract(_) | Tag::Overview(_) | Tag::Read(_) | Tag::Children(_) | Tag::Relations(_) | Tag::Write(_) | Tag::Link(_) | Tag::Unlink(_) => self.viewer_reply(tag, res, window, cx),
            Tag::Search => self.on_search_reply(res, cx),
            Tag::SessList | Tag::SessCreate | Tag::SessDelete | Tag::SessGet(_) | Tag::SessAdd(_) | Tag::SessCommit(_) => self.session_reply(tag, res, window, cx),
            Tag::TaskPoll(id) => self.task_reply(&id, res),
            Tag::MemLs(_) | Tag::MemRead(_) | Tag::MemPreview => self.memory_reply(tag, res, window, cx),
            Tag::Import { parent } => self.import_reply(&parent, res),
            Tag::Status | Tag::Tasks | Tag::Reindex | Tag::Export | Tag::PackImport | Tag::ConfigGet => self.admin_reply(tag, res, window, cx),
        }
    }

    // ---------- 渲染 ----------
    fn tab_label(&self, kind: &TabKind) -> (IconName, String) {
        match kind {
            TabKind::Viewer(v) => (if v.info.as_ref().is_some_and(|n| n.is_dir) { IconName::Folder } else { IconName::FileText }, crate::util::base_name(&v.uri)),
            TabKind::Search(_) => (IconName::Search, "检索".into()),
            TabKind::Session(_) => (IconName::MessageSquare, "会话".into()),
            TabKind::Memory(_) => (IconName::Brain, "记忆".into()),
            TabKind::Admin(_) => (IconName::Activity, "状态".into()),
        }
    }

    /// 自绘标题条：窗口用了透明标题栏，红绿灯浮在它上面；这里放标题和当前数据目录，可拖拽移动窗口
    fn render_titlebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let ws = hippo_core::config::Config::load().map(|c| c.workspace().display().to_string()).unwrap_or_default();
        let ws = ws.replace(&std::env::var("HOME").unwrap_or_default(), "~");
        h_flex()
            .h(px(38.))
            .w_full()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap_2()
            .bg(t.title_bar)
            .border_b_1()
            .border_color(t.title_bar_border)
            .window_control_area(WindowControlArea::Drag)
            .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.foreground.opacity(0.85)).child("Hippo"))
            .child(div().text_size(px(11.)).font_family(t.mono_font_family.clone()).text_color(t.muted_foreground).child(ws))
    }

    fn render_tab_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let accent = crate::theme::accent(theme.mode.is_dark());
        let labels: Vec<(IconName, String)> = self.tabs.iter().map(|t| self.tab_label(&t.kind)).collect();
        let (host, tab_count) = (cx.entity(), self.tabs.len());
        h_flex()
            .h(px(36.))
            .px_1()
            .items_stretch()
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex().id("tab-strip").flex_1().min_w_0().items_stretch().overflow_x_scroll().children(labels.into_iter().enumerate().map(|(i, (icon, title))| {
                    let active = i == self.active;
                    let (tab_id, has_uri) = (self.tabs[i].id, matches!(self.tabs[i].kind, TabKind::Viewer(_)));
                    let on = crate::menu::dispatcher(host.clone(), move |this, act, _, cx| this.tab_act(act, tab_id, cx));
                    let entries = crate::menu::tab_entries(i, tab_count, has_uri);
                    h_flex()
                        .id(("tab", i))
                        .px_3()
                        .gap_1p5()
                        .items_center()
                        .flex_shrink_0()
                        .cursor_pointer()
                        .text_size(px(13.))
                        .border_b_2()
                        .border_color(if active { accent } else { gpui_kit::transparent_black() })
                        .when(active, |d| d.font_weight(FontWeight::MEDIUM))
                        .when(!active, |d| d.text_color(theme.muted_foreground).hover(|s| s.bg(theme.muted.opacity(0.35))))
                        .child(Icon::new(icon).size_3p5().text_color(if active { accent } else { theme.muted_foreground }))
                        .child(div().max_w(px(160.)).truncate().child(title))
                        .child(Button::new(("tabx", i)).icon(IconName::X).ghost().xsmall().on_click(cx.listener(move |this, _, _, cx| this.close_tab(i, false, cx))))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.active = i;
                            cx.notify();
                        }))
                        .context_menu(crate::menu::menu_builder(entries, on))
                })),
            )
            .child(
                h_flex()
                    .gap_0p5()
                    .items_center()
                    .pl_2()
                    .child(Button::new("go-search").icon(IconName::Search).ghost().small().tooltip("检索 (cmd-k)").on_click(cx.listener(|this, _, w, cx| this.open_search(w, cx))))
                    .child(Button::new("go-session").icon(IconName::MessageSquare).ghost().small().tooltip("会话").on_click(cx.listener(|this, _, w, cx| this.open_sessions(w, cx))))
                    .child(Button::new("go-memory").icon(IconName::Brain).ghost().small().tooltip("记忆").on_click(cx.listener(|this, _, w, cx| this.open_memory(w, cx))))
                    .child(Button::new("go-admin").icon(IconName::Activity).ghost().small().tooltip("状态与管理").on_click(cx.listener(|this, _, w, cx| this.open_admin(w, cx)))),
            )
    }

    fn render_welcome(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let accent = crate::theme::accent(theme.mode.is_dark());
        let st = self.status.clone().unwrap_or(Value::Null);
        let stat = |label: &str, key: &str| {
            v_flex()
                .gap_0p5()
                .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).font_family(theme.mono_font_family.clone()).child(st[key].as_i64().map(|n| n.to_string()).unwrap_or_else(|| "-".into())))
                .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(label.to_string()))
        };
        let items: [(IconName, &str, &str); 4] = [
            (IconName::Search, "检索", "find 目录递归检索 · search 会话感知 · grep · glob"),
            (IconName::MessageSquare, "会话", "追加消息，commit 后归档并提取长期记忆"),
            (IconName::Brain, "记忆", "profile / preferences / entities / events / cases / patterns"),
            (IconName::Activity, "状态", "索引、后台任务、.hippack 导出导入、配置"),
        ];
        v_flex()
            .size_full()
            .px_8()
            .py_8()
            .gap_6()
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child("上下文数据库"))
                    .child(div().text_size(px(13.)).text_color(theme.muted_foreground).child("一棵 hippo:// 文件树，每个节点有 L0 摘要、L1 概览、L2 正文。从左侧点开节点，或从下面开始。")),
            )
            .child(
                h_flex()
                    .gap_8()
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.sidebar)
                    .child(stat("文件", "files"))
                    .child(stat("目录", "dirs"))
                    .child(stat("向量", "vectors"))
                    .child(stat("记忆", "memories"))
                    .child(stat("关联", "relations")),
            )
            .child(
                div().grid().grid_cols(2).gap_3().max_w(px(760.)).children(items.into_iter().enumerate().map(|(i, (icon, title, hint))| {
                    h_flex()
                        .id(("welcome", i))
                        .gap_3()
                        .p_3()
                        .items_center()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.list_hover).border_color(accent.opacity(0.5)))
                        .child(div().size(px(36.)).flex_shrink_0().flex().items_center().justify_center().rounded(px(8.)).bg(accent.opacity(0.12)).child(Icon::new(icon).size_4().text_color(accent)))
                        .child(v_flex().gap_0p5().min_w_0().child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(title)).child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(hint)))
                        .on_click(cx.listener(move |this, _, w, cx| match i {
                            0 => this.open_search(w, cx),
                            1 => this.open_sessions(w, cx),
                            2 => this.open_memory(w, cx),
                            _ => this.open_admin(w, cx),
                        }))
                })),
            )
            .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("快捷键：cmd-k 检索 · cmd-r 刷新目录树 · cmd-w 关闭标签"))
            .into_any_element()
    }

    fn render_main(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let content = match &self.engine {
            EngineState::Loading => v_flex().size_full().p_6().gap_2().child(div().text_xs().text_color(theme.muted_foreground).child("正在打开数据目录…")).child(ui::skeleton_rows(6, cx)).into_any_element(),
            EngineState::Failed(e) => v_flex()
                .size_full()
                .p_6()
                .gap_3()
                .child(h_flex().gap_2().items_center().text_color(theme.danger).child(Icon::new(IconName::CircleAlert).size_5()).child(div().font_weight(FontWeight::SEMIBOLD).child("无法打开数据目录")))
                .child(div().p_3().rounded_md().bg(theme.muted).font_family(theme.mono_font_family.clone()).text_sm().child(e.clone()))
                .child(div().text_xs().text_color(theme.muted_foreground).child(format!("配置文件：{}（可用环境变量 HIPPO_HOME 改目录）", hippo_core::config::Config::path().display())))
                .child(div().child(Button::new("retry").primary().small().icon(IconName::RefreshCw).label("重试").on_click(cx.listener(|this, _, _, cx| {
                    this.engine = EngineState::Loading;
                    this.backend.open_engine();
                    cx.notify();
                }))))
                .into_any_element(),
            EngineState::Ready => match self.tabs.get(self.active).map(|t| &t.kind) {
                None => self.render_welcome(cx),
                Some(TabKind::Viewer(_)) => self.render_viewer(self.active, cx),
                Some(TabKind::Search(_)) => self.render_search(self.active, cx),
                Some(TabKind::Session(_)) => self.render_sessions(self.active, cx),
                Some(TabKind::Memory(_)) => self.render_memory(self.active, cx),
                Some(TabKind::Admin(_)) => self.render_admin(self.active, cx),
            },
        };
        v_flex().flex_1().min_w_0().h_full().child(self.render_tab_bar(cx)).child(div().flex_1().min_h_0().child(content))
    }

    fn render_status(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let accent = crate::theme::accent(theme.mode.is_dark());
        let running = self.status.as_ref().and_then(|s| s["running_tasks"].as_u64()).unwrap_or(0) + self.watches.len() as u64;
        let (dot, label) = match &self.engine {
            EngineState::Loading => (theme.warning, "打开中".to_string()),
            EngineState::Failed(_) => (theme.danger, "引擎未就绪".to_string()),
            EngineState::Ready => (theme.success, "本地直连".to_string()),
        };
        let mono = theme.mono_font_family.clone();
        let dark = self.dark;
        let stat = |k: &str, v: String| h_flex().gap_1().child(div().child(k.to_string())).child(div().font_family(mono.clone()).text_color(theme.foreground.opacity(0.85)).child(v));
        h_flex()
            .h(px(26.))
            .px_3()
            .gap_4()
            .items_center()
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.border)
            .text_size(px(11.))
            .text_color(theme.muted_foreground)
            .child(h_flex().gap_1p5().items_center().child(div().size(px(7.)).rounded_full().bg(dot)).child(label))
            .when_some(self.status.clone(), |d, s| {
                d.child(stat("文件", s["files"].to_string()))
                    .child(stat("目录", s["dirs"].to_string()))
                    .child(stat("向量", s["vectors"].to_string()))
                    .child(stat("embedding", crate::util::embedding_label(&s)))
                    .child(stat("VLM", if s["vlm"].as_bool().unwrap_or(false) { "已配置" } else { "未配置" }.to_string()))
            })
            .child(div().flex_1())
            .when(running > 0, |d| d.child(h_flex().gap_1p5().items_center().child(div().size(px(7.)).rounded_full().bg(accent)).child(format!("{running} 个任务运行中"))))
            .child(Button::new("theme").icon(if dark { IconName::Sun } else { IconName::Moon }).ghost().xsmall().tooltip("切换深浅色").on_click(cx.listener(|this, _, _, cx| {
                this.dark = !this.dark;
                crate::theme::apply(this.dark, cx);
                cx.notify();
            })))
    }

    /// 右下角浮层提示
    fn render_toast(&self, cx: &App) -> Option<Div> {
        let t = self.toast.as_ref()?;
        let theme = cx.theme();
        let color = if t.err { theme.danger } else { theme.success };
        Some(
            div().absolute().bottom(px(38.)).right(px(16.)).child(
                h_flex()
                    .max_w(px(420.))
                    .gap_2()
                    .items_center()
                    .pl_2()
                    .pr_3()
                    .py_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .shadow_lg()
                    .text_size(px(12.))
                    .child(div().w(px(3.)).h(px(16.)).rounded_full().bg(color))
                    .child(Icon::new(if t.err { IconName::CircleAlert } else { IconName::Check }).size_3p5().text_color(color))
                    .child(div().text_color(theme.popover_foreground).child(t.text.clone())),
            ),
        )
    }
}

impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let modal = self.render_modal(window, cx);
        div()
            .id("root")
            .key_context("Hippo")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(theme.font_family.clone())
            .text_size(px(13.))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, w, cx| this.import_dropped(paths.paths(), w, cx)))
            .on_action(cx.listener(|this, _: &FocusSearch, w, cx| this.open_search(w, cx)))
            .on_action(cx.listener(|this, _: &RefreshTree, _, cx| {
                this.tree_refresh();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CloseTab, _, cx| this.close_tab(this.active, false, cx)))
            .on_action(cx.listener(|this, _: &NextTab, w, cx| this.cycle_tab(1, w, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, w, cx| this.cycle_tab(-1, w, cx)))
            .on_action(cx.listener(|this, _: &CloseModal, _, cx| {
                if !matches!(this.modal, Modal::None) {
                    this.modal = Modal::None;
                    cx.notify();
                }
            }))
            .child(
                v_flex()
                    .size_full()
                    .child(self.render_titlebar(cx))
                    .child(
                        div().flex_1().min_h_0().w_full().child(
                            h_resizable("main")
                                .child(resizable_panel().size(px(300.)).size_range(px(220.)..px(520.)).child(self.render_sidebar(cx)))
                                .child(resizable_panel().child(self.render_main(cx))),
                        ),
                    )
                    .child(self.render_status(cx)),
            )
            .children(self.render_toast(cx))
            .children(modal)
    }
}

/// 给弹层里的编辑器 / 输入框用的创建函数
pub fn new_input(window: &mut Window, cx: &mut Context<Workbench>, placeholder: &'static str, value: &str) -> Entity<InputState> {
    let v = value.to_string();
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(v))
}

pub fn new_editor(window: &mut Window, cx: &mut Context<Workbench>, placeholder: &'static str) -> Entity<EditorState> {
    cx.new(|cx| EditorState::new(window, cx).soft_wrap(true).placeholder(placeholder))
}
