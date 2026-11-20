//! 检索标签：find（目录递归）/ search（会话感知）/ grep / glob，结果用 DataTable 展示。
//! `parse_*` 把内核返回的 JSON 转成表格行，是纯函数（有单元测试）。

use std::time::Instant;

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    menu::PopupMenu,
    table::{Column, DataTable, TableDelegate, TableEvent, TableState},
    *,
};
use gpui_kit::assets::IconName;
use gpui_kit::{prelude::FluentBuilder, *};
use serde_json::{Value, json};

use crate::app::{Workbench, TabKind};
use crate::ui;
use crate::util::{jstr, one_line};
use crate::worker::Tag;

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Find,
    Search,
    Grep,
    Glob,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Find => "find 递归检索",
            Mode::Search => "search 会话感知",
            Mode::Grep => "grep 正文匹配",
            Mode::Glob => "glob 路径匹配",
        }
    }
}

/// 空结果时的说明：区分「库是空的」「语义没命中」「grep / glob 没匹配」，并给出下一步。
/// `vectors` 是库里的向量数（还没拿到状态时为 None）；grep / glob 不依赖向量，不看它
pub fn empty_text(mode: Mode, scope: &str, vectors: Option<u64>) -> String {
    let scoped = if scope.is_empty() { String::new() } else { format!("（范围：{scope}）") };
    match mode {
        Mode::Find | Mode::Search => match vectors {
            Some(0) => "库里还没有内容，先导入一些资源再检索".to_string(),
            Some(_) => format!("没有匹配的结果{scoped}。试试换个说法、放宽范围，或改用 grep 做精确匹配"),
            None => format!("没有匹配的结果{scoped}"),
        },
        Mode::Grep => format!("没有匹配的行{scoped}。grep 按正则匹配、不区分大小写，特殊字符（如 . ( [）需要转义"),
        Mode::Glob => format!("没有匹配的路径{scoped}。模式写法如 **/*.md、hippo://resources/*/readme*"),
    }
}

/// 检索进行中的提示：本地模型还在下载 / 加载时，查询要先等它，得说清楚在等什么
pub fn searching_text(embedding_state: &str) -> String {
    if embedding_state == "loading" {
        "检索中…（正在下载 / 加载本地模型，首次使用需要几十秒，请稍候）".to_string()
    } else {
        "检索中…".to_string()
    }
}

pub const CTX_TYPES: [(&str, &str); 4] = [("全部", ""), ("resource", "resource"), ("memory", "memory"), ("skill", "skill")];

#[derive(Default, Debug, PartialEq)]
pub struct Parsed {
    pub columns: Vec<(&'static str, f32)>,
    pub rows: Vec<Vec<String>>,
    pub uris: Vec<String>,
    pub plan: Vec<String>,
}

/// find / search 结果：memories + resources + skills 合并后按分数降序
/// 匹配原因的短标签（列宽有限，英文原文太长会被截断）
fn reason_label(r: &str) -> String {
    match r {
        "global" => "全局命中",
        "hierarchical" => "目录下钻",
        "global+hierarchical" => "全局+下钻",
        other => other,
    }
    .to_string()
}

pub fn parse_find(v: &Value) -> Parsed {
    let mut hits: Vec<&Value> = ["memories", "resources", "skills"].iter().filter_map(|k| v.get(*k).and_then(|x| x.as_array())).flatten().collect();
    hits.sort_by(|a, b| b["score"].as_f64().unwrap_or(0.0).partial_cmp(&a["score"].as_f64().unwrap_or(0.0)).unwrap_or(std::cmp::Ordering::Equal));
    let mut p = Parsed { columns: vec![("分数", 92.), ("层级", 56.), ("类型", 84.), ("URI", 340.), ("摘要 / 片段", 320.), ("匹配原因", 140.)], ..Default::default() };
    for h in hits {
        let snippet = if jstr(h, "snippet").is_empty() { jstr(h, "abstract") } else { jstr(h, "snippet") };
        let level = h["level"].as_u64().unwrap_or(0);
        let kind = if h["is_dir"].as_bool().unwrap_or(false) { format!("{}/目录", jstr(h, "context_type")) } else { jstr(h, "context_type") };
        p.rows.push(vec![format!("{:.3}", h["score"].as_f64().unwrap_or(0.0)), format!("L{level}"), kind, jstr(h, "uri"), one_line(&snippet, 160), reason_label(&jstr(h, "match_reason"))]);
        p.uris.push(jstr(h, "uri"));
    }
    p.plan = v.get("query_plan").and_then(|x| x.as_array()).map(|a| a.iter().map(|x| x["query"].as_str().map(String::from).unwrap_or_else(|| x.to_string())).collect()).unwrap_or_default();
    p
}

pub fn parse_grep(v: &Value) -> Parsed {
    let mut p = Parsed { columns: vec![("行", 60.), ("URI", 340.), ("内容", 600.)], ..Default::default() };
    for h in v.as_array().into_iter().flatten() {
        p.rows.push(vec![h["line"].as_u64().unwrap_or(0).to_string(), jstr(h, "uri"), one_line(&jstr(h, "content"), 240)]);
        p.uris.push(jstr(h, "uri"));
    }
    p
}

pub fn parse_glob(v: &Value) -> Parsed {
    let mut p = Parsed { columns: vec![("URI", 700.)], ..Default::default() };
    for u in v.as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
        p.rows.push(vec![u.to_string()]);
        p.uris.push(u.to_string());
    }
    p
}

pub struct ResultDelegate {
    columns: Vec<Column>,
    rows: Vec<Vec<String>>,
    pub uris: Vec<String>,
    empty: SharedString,
    max_score: f32,
    /// 右键菜单要回到 Workbench 上执行动作
    pub host: Option<WeakEntity<Workbench>>,
}

impl ResultDelegate {
    fn new() -> Self {
        Self { columns: vec![], rows: vec![], uris: vec![], empty: "输入查询后回车或点击运行".into(), max_score: 0.0, host: None }
    }

    fn load(&mut self, p: Parsed, empty: &str) {
        self.columns = p.columns.iter().enumerate().map(|(i, (name, w))| Column::new(format!("c{i}"), *name).width(px(*w)).resizable(true)).collect();
        self.max_score = p.rows.iter().filter_map(|r| r.first().and_then(|x| x.parse::<f32>().ok())).fold(0.0, f32::max);
        self.rows = p.rows;
        self.uris = p.uris;
        self.empty = empty.to_string().into();
    }
}

impl TableDelegate for ResultDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }
    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }
    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }
    fn render_td(&mut self, row_ix: usize, col_ix: usize, _w: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let text = self.rows.get(row_ix).and_then(|r| r.get(col_ix)).cloned().unwrap_or_default();
        let name = self.columns.get(col_ix).map(|c| c.name.to_string()).unwrap_or_default();
        let cell = div().size_full().flex().items_center().overflow_hidden().whitespace_nowrap();
        match name.as_str() {
            "分数" => cell.child(ui::score_bar(text.parse().unwrap_or(0.0), self.max_score, cx)),
            "层级" => cell.child(ui::level_chip(text.trim_start_matches('L').parse().unwrap_or(0), cx)),
            "URI" => cell.child(ui::uri_text(&text, cx)),
            "类型" | "匹配原因" | "行" => cell.text_color(cx.theme().muted_foreground).child(text),
            _ => cell.child(text),
        }
    }
    fn context_menu(&mut self, row_ix: usize, menu: PopupMenu, _w: &mut Window, _cx: &mut Context<TableState<Self>>) -> PopupMenu {
        let (Some(uri), Some(host)) = (self.uris.get(row_ix).cloned(), self.host.as_ref().and_then(|h| h.upgrade())) else { return menu };
        let on = crate::menu::dispatcher(host, move |this, act, w, cx| this.search_act(act, &uri, w, cx));
        crate::menu::build_menu(menu, &crate::menu::search_entries(), &on)
    }
    fn render_empty(&mut self, _w: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        v_flex().size_full().items_center().justify_center().gap_2().text_color(cx.theme().muted_foreground).child(Icon::new(IconName::Search).size_5()).child(div().text_sm().child(self.empty.clone()))
    }
}

pub struct SearchTab {
    pub query: Entity<InputState>,
    pub scope: Entity<InputState>,
    pub limit: Entity<InputState>,
    pub session: Entity<InputState>,
    pub table: Entity<TableState<ResultDelegate>>,
    pub mode: Mode,
    pub run_mode: Mode,
    /// 本次检索用的范围（空结果提示里要提到）
    pub run_scope: String,
    pub ctx_type: usize,
    pub include_dirs: bool,
    pub running: Option<Instant>,
    pub status: String,
    pub error: Option<String>,
    pub plan: Vec<String>,
}

impl Workbench {
    pub fn search_mut(&mut self) -> Option<&mut SearchTab> {
        self.tabs.iter_mut().find_map(|t| match &mut t.kind {
            TabKind::Search(s) => Some(s),
            _ => None,
        })
    }

    /// 切到检索标签（没有就新建）并聚焦查询框
    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| matches!(t.kind, TabKind::Search(_))) {
            self.active = ix;
        } else {
            let mk = |window: &mut Window, cx: &mut Context<Self>, ph: &'static str, v: &str| {
                let v = v.to_string();
                cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(v))
            };
            let query = mk(window, cx, "查询文本（grep / glob 模式下为 pattern）", "");
            let scope = mk(window, cx, "范围 target_uri，留空为全部", "");
            let limit = mk(window, cx, "条数", "10");
            let session = mk(window, cx, "session_id（可选）", "");
            let table = cx.new(|cx| TableState::new(ResultDelegate::new(), window, cx).col_resizable(true).sortable(false));
            let host = cx.entity().downgrade();
            table.update(cx, |t, _| t.delegate_mut().host = Some(host));
            cx.subscribe_in(&table, window, |this, table, ev: &TableEvent, window, cx| {
                if let TableEvent::SelectRow(ix) | TableEvent::DoubleClickedRow(ix) = ev
                    && let Some(u) = table.read(cx).delegate().uris.get(*ix).cloned()
                {
                    this.open_viewer(&u, window, cx);
                }
            })
            .detach();
            cx.subscribe_in(&query, window, |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.run_search(cx);
                }
            })
            .detach();
            let s = SearchTab {
                query,
                scope,
                limit,
                session,
                table,
                mode: Mode::Find,
                run_mode: Mode::Find,
                run_scope: String::new(),
                ctx_type: 0,
                include_dirs: false,
                running: None,
                status: String::new(),
                error: None,
                plan: vec![],
            };
            self.push_tab(TabKind::Search(s));
        }
        if let Some(s) = self.search_mut() {
            let h = s.query.read(cx).focus_handle(cx);
            window.defer(cx, move |window, cx| h.focus(window, cx));
        }
        cx.notify();
    }

    pub fn run_search(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.search_mut() else { return };
        let q = s.query.read(cx).value().trim().to_string();
        if q.is_empty() || s.running.is_some() {
            return;
        }
        let scope = s.scope.read(cx).value().trim().to_string();
        let limit: Option<usize> = s.limit.read(cx).value().trim().parse().ok();
        let session = s.session.read(cx).value().trim().to_string();
        let mut a = json!({});
        let op = match s.mode {
            Mode::Find | Mode::Search => {
                a["query"] = json!(q);
                a["limit"] = json!(limit.unwrap_or(10));
                a["include_dirs"] = json!(s.include_dirs);
                if !scope.is_empty() {
                    a["target_uri"] = json!(scope);
                }
                if s.ctx_type > 0 {
                    a["context_type"] = json!(CTX_TYPES[s.ctx_type].1);
                }
                if s.mode == Mode::Search && !session.is_empty() {
                    a["session_id"] = json!(session);
                }
                if s.mode == Mode::Find { "search.find" } else { "search.search" }
            }
            Mode::Grep => {
                a["pattern"] = json!(q);
                a["case_insensitive"] = json!(true);
                a["node_limit"] = json!(limit.unwrap_or(200));
                if !scope.is_empty() {
                    a["uri"] = json!(scope);
                }
                "search.grep"
            }
            Mode::Glob => {
                a["pattern"] = json!(q);
                a["node_limit"] = json!(limit.unwrap_or(1000));
                if !scope.is_empty() {
                    a["uri"] = json!(scope);
                }
                "search.glob"
            }
        };
        s.running = Some(Instant::now());
        s.run_mode = s.mode;
        s.run_scope = scope;
        s.error = None;
        s.status = String::new(); // 进行中的提示在渲染时按最新的模型状态算
        self.backend.call(Tag::Search, op, a);
        // 刷新一次状态：本地模型还在加载时，界面要说清楚在等什么；结束后状态栏的向量数也跟着更新
        self.request_status();
        cx.notify();
    }

    pub fn on_search_reply(&mut self, res: Result<Value, String>, cx: &mut Context<Self>) {
        let vectors = self.status.as_ref().and_then(|st| st["vectors"].as_u64());
        let Some(s) = self.search_mut() else { return };
        let ms = s.running.take().map(|t| t.elapsed().as_millis()).unwrap_or(0);
        let (run_mode, run_scope) = (s.run_mode, s.run_scope.clone());
        match res {
            Ok(v) => {
                let p = match s.run_mode {
                    Mode::Find | Mode::Search => parse_find(&v),
                    Mode::Grep => parse_grep(&v),
                    Mode::Glob => parse_glob(&v),
                };
                s.status = format!("{} 条结果 · {ms} ms", p.rows.len());
                s.plan = p.plan.clone();
                s.table.update(cx, |t, cx| {
                    t.delegate_mut().load(p, &empty_text(run_mode, &run_scope, vectors));
                    t.refresh(cx);
                });
            }
            Err(e) => {
                s.status = String::new();
                s.error = Some(e);
            }
        }
        cx.notify();
    }

    pub fn render_search(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let TabKind::Search(s) = &self.tabs[ix].kind else { return div().into_any_element() };
        let (mode, ctx_type, include_dirs, running) = (s.mode, s.ctx_type, s.include_dirs, s.running.is_some());
        let (query, scope, limit, session, table) = (s.query.clone(), s.scope.clone(), s.limit.clone(), s.session.clone(), s.table.clone());
        let (mut status, error, plan) = (s.status.clone(), s.error.clone(), s.plan.clone());
        if running {
            status = searching_text(self.status.as_ref().and_then(|st| st["embedding_state"].as_str()).unwrap_or(""));
        }
        let semantic = matches!(mode, Mode::Find | Mode::Search);
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&query).prefix(Icon::new(IconName::Search).small()).cleanable(true)))
                            .child(Button::new("s-run").primary().icon(IconName::Search).label(if running { "检索中" } else { "检索" }).disabled(running).on_click(cx.listener(|this, _, _, cx| this.run_search(cx)))),
                    )
                    .child(h_flex().gap_1().children([Mode::Find, Mode::Search, Mode::Grep, Mode::Glob].into_iter().enumerate().map(|(i, m)| {
                        ui::toggle(("smode", i), m.label(), m == mode).on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(s) = this.search_mut() {
                                s.mode = m;
                            }
                            cx.notify();
                        }))
                    })))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(ui::field("范围 target_uri", &scope, cx))
                            .child(div().w(px(90.)).child(ui::field("条数", &limit, cx)))
                            .when(mode == Mode::Search, |d| d.child(ui::field("会话 session_id", &session, cx))),
                    )
                    .when(semantic, |d| {
                        d.child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(div().text_xs().text_color(theme.muted_foreground).pr_1().child("上下文类型"))
                                .children(CTX_TYPES.iter().enumerate().map(|(i, (label, _))| {
                                    ui::toggle(("sctx", i), *label, i == ctx_type).on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.search_mut() {
                                            s.ctx_type = i;
                                        }
                                        cx.notify();
                                    }))
                                }))
                                .child(div().w(px(12.)))
                                .child(ui::toggle("sdirs", "包含目录", include_dirs).on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(s) = this.search_mut() {
                                        s.include_dirs = !s.include_dirs;
                                    }
                                    cx.notify();
                                }))),
                        )
                    }),
            )
            .child(div().flex_1().min_h_0().child(match &error {
                Some(e) => div().p_4().text_sm().text_color(theme.danger).child(e.clone()).into_any_element(),
                None => DataTable::new(&table).into_any_element(),
            }))
            .child(
                v_flex()
                    .flex_shrink_0()
                    .px_3()
                    .py_1p5()
                    .gap_0p5()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if status.is_empty() { "点击结果行在查看器中打开".to_string() } else { status })
                    .when(!plan.is_empty(), |d| d.child(div().truncate().font_family(theme.mono_font_family.clone()).child(format!("查询规划：{}", plan.join("  ·  ")))))
                    .into_any_element(),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn find_rows_sorted_by_score_across_buckets() {
        let v = json!({
            "memories": [{"uri": "hippo://user/default/memories/a.md", "context_type": "memory", "is_dir": false, "level": 2, "score": 0.5, "abstract": "记忆摘要", "snippet": "", "match_reason": "vec"}],
            "resources": [{"uri": "hippo://resources/d", "context_type": "resource", "is_dir": true, "level": 0, "score": 0.9, "abstract": "目录", "snippet": "命中\n片段", "match_reason": "bm25"}],
            "skills": [], "total": 2,
            "query_plan": [{"query": "x", "priority": 1}]
        });
        let p = parse_find(&v);
        assert_eq!(p.uris, ["hippo://resources/d", "hippo://user/default/memories/a.md"]);
        assert_eq!(p.rows[0], ["0.900", "L0", "resource/目录", "hippo://resources/d", "命中 片段", "bm25"]);
        assert_eq!(p.rows[1][4], "记忆摘要");
        assert_eq!(p.plan.len(), 1);
        assert_eq!(p.columns.len(), p.rows[0].len());
    }

    // 为什么单独测：检索页的提示文案决定用户遇到「没结果」「一直转圈」时知道该做什么。
    // 错了在界面上表现为：库是空的却让用户「换个说法」；本地模型还在下载却只显示「检索中…」。
    #[core::prelude::v1::test]
    fn empty_text_explains_why_there_is_nothing() {
        assert!(empty_text(Mode::Find, "", Some(0)).contains("先导入"), "库里一条向量都没有：应引导去导入，而不是让用户换说法");
        assert!(empty_text(Mode::Search, "", Some(0)).contains("先导入"));
        let t = empty_text(Mode::Find, "", Some(120));
        assert!(t.contains("换个说法") && t.contains("grep"), "语义检索没命中：给出下一步：{t}");
        let t = empty_text(Mode::Find, "hippo://resources/kb", Some(120));
        assert!(t.contains("hippo://resources/kb"), "限定了范围时要提醒是在这个范围内搜的：{t}");
        assert!(empty_text(Mode::Grep, "", Some(0)).contains("正则"), "grep 不依赖向量，库里没向量也不该提示去导入：只说明模式");
        assert!(empty_text(Mode::Glob, "", Some(120)).contains("**/*.md"), "glob 给出写法示例");
        assert!(empty_text(Mode::Find, "", None).contains("没有匹配"), "还没拿到状态时退回通用文案");
    }

    #[core::prelude::v1::test]
    fn searching_text_mentions_model_download_only_when_relevant() {
        assert_eq!(searching_text("ready"), "检索中…");
        assert_eq!(searching_text("pending"), "检索中…");
        assert!(searching_text("loading").contains("下载") && searching_text("loading").contains("首次"), "模型加载中要说明在等什么");
        assert_eq!(searching_text(""), "检索中…", "没有状态字段（旧服务端）时不乱说");
    }

    #[core::prelude::v1::test]
    fn grep_and_glob_rows() {
        let g = parse_grep(&json!([{"uri": "hippo://r/a.md", "line": 3, "content": "hello"}]));
        assert_eq!(g.rows, [["3", "hippo://r/a.md", "hello"]]);
        let g = parse_glob(&json!(["hippo://r/a.md", "hippo://r/b.md"]));
        assert_eq!(g.uris.len(), 2);
        assert_eq!(parse_find(&json!({})).rows.len(), 0);
    }
}
