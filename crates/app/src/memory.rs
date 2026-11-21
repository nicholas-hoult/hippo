//! 记忆标签：按类别浏览 user/agent 记忆目录，预览文本的记忆提取（memories.preview，不写库）。

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    input::{Editor, EditorState},
    *,
};
use gpui_kit::assets::IconName;
use gpui_kit::{prelude::FluentBuilder, *};
use serde_json::{Value, json};

use crate::app::{Workbench, TabKind};
use crate::tree::Node;
use crate::util::{fmt_size, jstr, one_line};
use crate::worker::Tag;

/// (分组, 类别名, 相对 memories/ 的路径, 是否单文件)
const CATEGORIES: [(&str, &str, &str, bool); 6] = [
    ("用户记忆", "profile", "profile.md", true),
    ("用户记忆", "preferences", "preferences", false),
    ("用户记忆", "entities", "entities", false),
    ("用户记忆", "events", "events", false),
    ("智能体记忆", "cases", "cases", false),
    ("智能体记忆", "patterns", "patterns", false),
];

/// 提取预览的结果提示。没提取到东西时说明原因：没配 VLM 只按规则提取，配置后更准
pub fn preview_summary(count: usize, vlm_configured: bool) -> String {
    match (count, vlm_configured) {
        (0, true) => "没有提取到值得长期记住的内容（仅预览，未写入）".to_string(),
        (0, false) => "没有提取到值得长期记住的内容。未配置 VLM，只按规则提取，配置 VLM 后更准（仅预览，未写入）".to_string(),
        (n, _) => format!("提取出 {n} 条候选记忆（仅预览，未写入）"),
    }
}

pub fn category_uri(index: usize, user: &str, agent: &str) -> String {
    let (group, _, rel, _) = CATEGORIES[index];
    if group == "用户记忆" { format!("hippo://user/{user}/memories/{rel}") } else { format!("hippo://agent/{agent}/memories/{rel}") }
}

/// 把一段对话文本拆成消息：行首 `user:` / `assistant:` / `system:` / `tool:` 开新消息，
/// 其余行并入上一条；开头没有前缀的文字按 user 处理
pub fn parse_messages(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for line in text.lines() {
        let prefixed = ["user", "assistant", "system", "tool"].iter().find_map(|r| {
            let l = line.trim_start();
            l.strip_prefix(r).and_then(|rest| rest.strip_prefix(':').or_else(|| rest.strip_prefix('：'))).map(|rest| (r.to_string(), rest.trim().to_string()))
        });
        match (prefixed, out.last_mut()) {
            (Some(m), _) => out.push(m),
            (None, Some(last)) => {
                last.1.push('\n');
                last.1.push_str(line);
            }
            (None, None) if !line.trim().is_empty() => out.push(("user".into(), line.to_string())),
            _ => {}
        }
    }
    out.into_iter().map(|(r, t)| (r, t.trim().to_string())).filter(|(_, t)| !t.is_empty()).collect()
}

pub struct MemoryTab {
    pub sel: usize,
    pub files: Vec<Node>,
    pub note: Option<String>,
    pub open: Option<String>,
    pub content: Entity<EditorState>,
    pub preview_in: Entity<EditorState>,
    pub candidates: Vec<(String, String, String)>,
    pub preview_msg: Option<(bool, String)>,
}

impl Workbench {
    pub fn memory_mut(&mut self) -> Option<&mut MemoryTab> {
        self.tabs.iter_mut().find_map(|t| match &mut t.kind {
            TabKind::Memory(m) => Some(m),
            _ => None,
        })
    }

    pub fn open_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| matches!(t.kind, TabKind::Memory(_))) {
            self.active = ix;
        } else {
            let content = cx.new(|cx| EditorState::new(window, cx).soft_wrap(true));
            let preview_in = cx.new(|cx| EditorState::new(window, cx).soft_wrap(true).placeholder("粘贴一段对话。行首用 user: / assistant: 区分角色，无前缀按 user 处理"));
            self.push_tab(TabKind::Memory(MemoryTab { sel: 0, files: vec![], note: None, open: None, content, preview_in, candidates: vec![], preview_msg: None }));
            self.memory_select(0, window, cx);
        }
        cx.notify();
    }

    pub fn memory_select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let uri = category_uri(index, &self.backend.ctx.user, &self.backend.ctx.agent);
        let single = CATEGORIES[index].3;
        if let Some(m) = self.memory_mut() {
            m.sel = index;
            m.files.clear();
            m.note = None;
            m.open = None;
            let c = m.content.clone();
            c.update(cx, |e, cx| e.set_value("", window, cx));
        }
        if single {
            self.backend.call(Tag::MemRead(uri.clone()), "content.read", json!({"uri": uri}));
        } else {
            self.backend.call(Tag::MemLs(uri.clone()), "fs.ls", json!({"uri": uri}));
        }
    }

    pub fn memory_reply(&mut self, tag: Tag, res: Result<Value, String>, window: &mut Window, cx: &mut Context<Self>) {
        match tag {
            Tag::MemLs(uri) => {
                let sel_uri = self.memory_mut().map(|m| m.sel).map(|i| category_uri(i, &self.backend.ctx.user.clone(), &self.backend.ctx.agent.clone()));
                if sel_uri.as_deref() != Some(uri.as_str()) {
                    return;
                }
                if let Some(m) = self.memory_mut() {
                    match res {
                        Ok(v) => {
                            m.files = v.as_array().map(|a| a.iter().filter_map(Node::from_json).collect()).unwrap_or_default();
                            m.note = m.files.is_empty().then(|| "该类别下还没有记忆".to_string());
                        }
                        Err(_) => m.note = Some("目录尚不存在（还没有这类记忆）".into()),
                    }
                }
            }
            Tag::MemRead(uri) => {
                if let Some(m) = self.memory_mut() {
                    let text = match res {
                        Ok(v) => v.as_str().unwrap_or("").to_string(),
                        Err(e) if e.contains("NOT_FOUND") => "这里还没有记忆。\n\n在「会话」页点「提交归档」后，系统会把长期记忆写到这个位置。".to_string(),
                        Err(e) => format!("读取失败：{e}"),
                    };
                    m.open = Some(uri);
                    let c = m.content.clone();
                    c.update(cx, |e, cx| e.set_value(text, window, cx));
                }
            }
            Tag::MemPreview => {
                let vlm = self.status.as_ref().and_then(|st| st["vlm"].as_bool()).unwrap_or(false);
                if let Some(m) = self.memory_mut() {
                    match res {
                        Ok(v) => {
                            m.candidates = v.as_array().map(|a| a.iter().map(|c| (jstr(c, "category"), jstr(c, "title"), jstr(c, "content"))).collect()).unwrap_or_default();
                            m.preview_msg = Some((false, preview_summary(m.candidates.len(), vlm)));
                        }
                        Err(e) => m.preview_msg = Some((true, format!("提取失败：{e}"))),
                    }
                }
            }
            _ => {}
        }
        cx.notify();
    }

    pub fn render_memory(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let TabKind::Memory(m) = &self.tabs[ix].kind else { return div().into_any_element() };
        let (sel, files, note, open, content, preview_in) = (m.sel, m.files.clone(), m.note.clone(), m.open.clone(), m.content.clone(), m.preview_in.clone());
        let (candidates, preview_msg) = (m.candidates.clone(), m.preview_msg.clone());
        let (user, agent) = (self.backend.ctx.user.clone(), self.backend.ctx.agent.clone());

        let mut cat_col = v_flex().flex_shrink_0().p_1().border_b_1().border_color(theme.border);
        let mut last_group = "";
        for (i, (group, label, _, _)) in CATEGORIES.iter().enumerate() {
            if *group != last_group {
                last_group = group;
                cat_col = cat_col.child(div().px_2().pt_2().pb_1().text_xs().text_color(theme.muted_foreground).child(*group));
            }
            let on = i == sel;
            cat_col = cat_col.child(
                h_flex()
                    .id(("mcat", i))
                    .h(px(28.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .cursor_pointer()
                    .when(on, |d| d.bg(theme.accent))
                    .hover(|d| d.bg(theme.accent))
                    .child(Icon::new(if CATEGORIES[i].3 { IconName::FileText } else { IconName::Folder }).size_3p5().text_color(theme.muted_foreground))
                    .child(div().text_sm().child(*label))
                    .on_click(cx.listener(move |this, _, w, cx| this.memory_select(i, w, cx))),
            );
        }
        let left = v_flex()
            .w(px(250.))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(theme.border)
            .child(cat_col)
            .child(
                v_flex().id("mem-files").flex_1().overflow_y_scroll().p_1().children(files.into_iter().enumerate().map(|(i, n)| {
                    let u = n.uri.clone();
                    let on = open.as_deref() == Some(n.uri.as_str());
                    v_flex()
                        .id(("mfile", i))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .when(on, |d| d.bg(theme.accent))
                        .hover(|d| d.bg(theme.accent))
                        .child(div().truncate().text_sm().child(n.name.clone()))
                        .child(div().truncate().text_xs().text_color(theme.muted_foreground).child(if n.abstract_.is_empty() { fmt_size(n.size) } else { one_line(&n.abstract_, 60) }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.backend.call(Tag::MemRead(u.clone()), "content.read", json!({"uri": u}));
                            cx.notify();
                        }))
                })),
            )
            .when_some(note, |d, n| d.child(div().p_3().text_xs().text_color(theme.muted_foreground).child(n)));

        let open_uri = open.clone();
        let viewer = v_flex()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(34.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().flex_1().truncate().text_xs().font_family(theme.mono_font_family.clone()).child(open.clone().unwrap_or_else(|| category_uri(sel, &user, &agent))))
                    .when_some(open_uri, |d, u| d.child(Button::new("mem-open").ghost().xsmall().icon(IconName::ArrowRight).label("在查看器中打开").on_click(cx.listener(move |this, _, w, cx| this.open_viewer(&u, w, cx))))),
            )
            .child(div().flex_1().min_h_0().p_3().child(Editor::new(&content).bordered(false).p_0().h_full().readonly(true).font_family(theme.mono_font_family.clone()).text_size(theme.mono_font_size)));

        let preview = v_flex()
            .h(px(300.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .h(px(34.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child("记忆提取预览"))
                    .child(div().flex_1().truncate().text_xs().text_color(if preview_msg.as_ref().is_some_and(|p| p.0) { theme.danger } else { theme.muted_foreground }).child(preview_msg.map(|p| p.1).unwrap_or_default()))
                    .child(Button::new("mem-preview").primary().small().icon(IconName::Play).label("提取").on_click(cx.listener(|this, _, _, cx| {
                        let Some(m) = this.memory_mut() else { return };
                        let msgs: Vec<Value> = parse_messages(m.preview_in.read(cx).value().as_ref()).into_iter().map(|(r, c)| json!({"role": r, "content": c})).collect();
                        if msgs.is_empty() {
                            m.preview_msg = Some((true, "请先输入对话文本".into()));
                        } else {
                            m.preview_msg = Some((false, "提取中…".into()));
                            this.backend.call(Tag::MemPreview, "memories.preview", json!({"messages": msgs}));
                        }
                        cx.notify();
                    }))),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .px_3()
                    .pb_3()
                    .child(div().flex_1().min_w_0().h_full().child(Editor::new(&preview_in).h_full()))
                    .child(
                        v_flex()
                            .id("mem-cands")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scroll()
                            .gap_1p5()
                            .when(candidates.is_empty(), |d| d.child(div().p_2().text_sm().text_color(theme.muted_foreground).child("点「提取」后，候选记忆会显示在这里。这里只是预览，不会写入记忆库。")))
                            .children(candidates.into_iter().map(|(cat, title, body)| {
                                v_flex()
                                    .p_2()
                                    .gap_0p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(theme.border)
                                    .child(h_flex().gap_2().child(div().text_xs().text_color(theme.primary).child(cat)).child(div().flex_1().truncate().text_sm().font_weight(FontWeight::MEDIUM).child(title)))
                                    .child(div().text_xs().text_color(theme.muted_foreground).line_clamp(4).child(body))
                            })),
                    ),
            );

        h_flex().size_full().child(left).child(v_flex().flex_1().min_w_0().h_full().child(viewer).child(preview)).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn parse_messages_prefix_and_continuation() {
        let m = parse_messages("user: 我喜欢咖啡\n不加糖\nassistant：记住了\nuser:好");
        assert_eq!(m.len(), 3);
        assert_eq!(m[0], ("user".into(), "我喜欢咖啡\n不加糖".into()));
        assert_eq!(m[1], ("assistant".into(), "记住了".into()));
        assert_eq!(m[2].1, "好");
    }

    #[core::prelude::v1::test]
    fn parse_messages_unprefixed_is_user() {
        assert_eq!(parse_messages("\n我叫小明\n住在北京"), vec![("user".to_string(), "我叫小明\n住在北京".to_string())]);
        assert!(parse_messages("  \n").is_empty());
    }

    // 为什么单独测：提取预览是用户判断「记忆功能到底有没有用」的唯一入口。
    // 没提取到东西时不说原因，用户会以为功能坏了；没配 VLM 时只按规则提取，必须让人知道。
    #[core::prelude::v1::test]
    fn preview_summary_explains_empty_results() {
        assert_eq!(preview_summary(3, true), "提取出 3 条候选记忆（仅预览，未写入）");
        assert_eq!(preview_summary(3, false), "提取出 3 条候选记忆（仅预览，未写入）");
        assert_eq!(preview_summary(0, true), "没有提取到值得长期记住的内容（仅预览，未写入）");
        let t = preview_summary(0, false);
        assert!(t.contains("没有提取到") && t.contains("VLM"), "没配 VLM 且没结果：要提示这是按规则提取、配置 VLM 后更准：{t}");
    }

    #[core::prelude::v1::test]
    fn category_uris() {
        assert_eq!(category_uri(0, "u", "a"), "hippo://user/u/memories/profile.md");
        assert_eq!(category_uri(4, "u", "a"), "hippo://agent/a/memories/cases");
    }
}
