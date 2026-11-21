//! 会话标签：会话列表、消息、添加消息、commit（后台任务 + 轮询）、已使用上下文。

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    input::{Editor, EditorState},
    *,
};
use gpui_kit::assets::IconName;
use gpui_kit::{prelude::FluentBuilder, *};
use serde_json::{Value, json};

use crate::app::{Workbench, Confirm, Modal, TabKind, Watch};
use crate::ui;
use crate::util::{fmt_time, jstr, ju64};
use crate::worker::Tag;

pub const ROLES: [&str; 4] = ["user", "assistant", "system", "tool"];

#[derive(Clone)]
pub struct SessItem {
    pub id: String,
    /// ISO 创建时间，旧数据可能没有
    pub created: String,
    pub messages: u64,
    pub commits: u64,
}

/// 解析 sessions.list，按创建时间从新到旧排（缺时间的排最后）。
/// 会话 id 是随机的 s_<hex>，按 id 排序没有意义
pub fn parse_session_list(v: &Value) -> Vec<SessItem> {
    let mut list: Vec<SessItem> = v
        .as_array()
        .map(|a| a.iter().map(|x| SessItem { id: jstr(x, "session_id"), created: jstr(x, "created_at"), messages: ju64(x, "message_count"), commits: ju64(x, "commit_count") }).collect())
        .unwrap_or_default();
    // ISO 时间字符串可直接按字典序比较；空串（没有时间）最小，倒序后在最后
    list.sort_by(|a, b| b.created.cmp(&a.created));
    list
}

/// 列表项的第二行：创建时间（月-日 时:分，左栏只有 250px，带年份会把后面的计数挤掉）· 消息数 · 归档次数
pub fn session_subtitle(it: &SessItem) -> String {
    let counts = format!("{} 条消息 · 归档 {} 次", it.messages, it.commits);
    if it.created.is_empty() { counts } else { format!("{} · {counts}", fmt_time(&it.created).chars().skip(5).take(11).collect::<String>()) }
}

pub struct SessionTab {
    pub list: Vec<SessItem>,
    pub selected: Option<String>,
    pub detail: Option<Value>,
    pub role: usize,
    pub input: Entity<EditorState>,
    /// 消息区的滚动句柄：打开会话 / 添加消息后滚到最新一条
    pub msgs_scroll: ScrollHandle,
    pub commit: Option<(bool, String)>,
    pub err: Option<String>,
}

/// 消息的文本：把 parts 里的 text 拼起来，非文本部分显示类型占位
pub fn message_text(m: &Value) -> String {
    let parts = m.get("parts").and_then(|p| p.as_array());
    let Some(parts) = parts else { return jstr(m, "content") };
    parts
        .iter()
        .map(|p| match p.get("text").and_then(|t| t.as_str()) {
            Some(t) => t.to_string(),
            None => format!("[{}]", p.get("type").and_then(|t| t.as_str()).unwrap_or("part")),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `memories_extracted` 可能是 {类别: 数量} 也可能是别的形状
pub fn fmt_extracted(v: &Value) -> String {
    match v {
        Value::Object(m) if !m.is_empty() => {
            let mut parts: Vec<String> = m.iter().map(|(k, n)| format!("{k} {n}")).collect();
            parts.sort();
            parts.join("，")
        }
        Value::Object(_) | Value::Null => "0 条".into(),
        other => other.to_string(),
    }
}

impl Workbench {
    pub fn sessions_mut(&mut self) -> Option<&mut SessionTab> {
        self.tabs.iter_mut().find_map(|t| match &mut t.kind {
            TabKind::Session(s) => Some(s),
            _ => None,
        })
    }

    pub fn open_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| matches!(t.kind, TabKind::Session(_))) {
            self.active = ix;
        } else {
            let input = cx.new(|cx| EditorState::new(window, cx).soft_wrap(true).placeholder("消息内容"));
            self.push_tab(TabKind::Session(SessionTab { list: vec![], selected: None, detail: None, role: 0, input, msgs_scroll: ScrollHandle::new(), commit: None, err: None }));
            self.backend.call(Tag::SessList, "sessions.list", json!({}));
        }
        cx.notify();
    }

    pub fn session_select(&mut self, id: &str) {
        if let Some(s) = self.sessions_mut() {
            s.selected = Some(id.to_string());
            s.detail = None;
            s.commit = None;
        }
        self.backend.call(Tag::SessGet(id.to_string()), "sessions.get", json!({"session_id": id}));
    }

    pub fn session_reply(&mut self, tag: Tag, res: Result<Value, String>, window: &mut Window, cx: &mut Context<Self>) {
        match tag {
            Tag::SessList => {
                let mut first = None;
                let mut need_get = false;
                if let Some(s) = self.sessions_mut() {
                    match res {
                        Ok(v) => {
                            s.list = parse_session_list(&v);
                            s.err = None;
                            first = s.list.first().map(|x| x.id.clone());
                            if s.selected.as_ref().is_some_and(|sel| !s.list.iter().any(|x| &x.id == sel)) {
                                s.selected = None;
                                s.detail = None;
                            }
                            need_get = s.selected.is_none();
                        }
                        Err(e) => s.err = Some(e),
                    }
                }
                if let (true, Some(id)) = (need_get, first) {
                    self.session_select(&id);
                }
            }
            Tag::SessCreate => match res {
                Ok(v) => {
                    self.backend.call(Tag::SessList, "sessions.list", json!({}));
                    self.session_select(&jstr(&v, "session_id"));
                }
                Err(e) => self.toast_err(format!("新建会话失败：{e}")),
            },
            Tag::SessDelete => {
                match res {
                    Ok(_) => self.toast_ok("已删除会话"),
                    Err(e) => self.toast_err(format!("删除失败：{e}")),
                }
                self.backend.call(Tag::SessList, "sessions.list", json!({}));
            }
            Tag::SessGet(id) => {
                if let Some(s) = self.sessions_mut().filter(|s| s.selected.as_deref() == Some(id.as_str())) {
                    match res {
                        Ok(v) => {
                            s.detail = Some(v);
                            s.msgs_scroll.scroll_to_bottom();
                        }
                        Err(e) => s.err = Some(e),
                    }
                }
            }
            Tag::SessAdd(id) => match res {
                Ok(_) => {
                    if let Some(s) = self.sessions_mut() {
                        let input = s.input.clone();
                        input.update(cx, |e, cx| e.set_value("", window, cx));
                    }
                    self.backend.call(Tag::SessGet(id.clone()), "sessions.get", json!({"session_id": id}));
                    self.backend.call(Tag::SessList, "sessions.list", json!({}));
                }
                Err(e) => self.toast_err(format!("添加消息失败：{e}")),
            },
            Tag::SessCommit(id) => match res {
                Ok(v) => {
                    let task = jstr(&v, "task_id");
                    if let Some(s) = self.sessions_mut() {
                        s.commit = Some((false, format!("已提交归档，后台提取记忆中（{task}）…")));
                    }
                    if !task.is_empty() {
                        self.watches.push(Watch { task_id: task, session: id });
                    }
                }
                Err(e) => {
                    if let Some(s) = self.sessions_mut() {
                        s.commit = Some((true, format!("提交失败：{e}")));
                    }
                }
            },
            _ => {}
        }
        cx.notify();
    }

    /// 任务轮询结果：完成后展示提取计数并刷新目录树
    pub fn task_reply(&mut self, task_id: &str, res: Result<Value, String>) {
        let Some(pos) = self.watches.iter().position(|w| w.task_id == task_id) else { return };
        let session = self.watches[pos].session.clone();
        let (done, line) = match &res {
            Ok(v) => match jstr(v, "status").as_str() {
                "done" => (true, (false, format!("提交完成：提取记忆 {}（候选 {} 条）", fmt_extracted(&v["result"]["memories_extracted"]), ju64(&v["result"], "candidates")))),
                "failed" => (true, (true, format!("记忆提取失败：{}", jstr(v, "error")))),
                _ => (false, (false, "记忆提取中…".into())),
            },
            Err(e) => (true, (true, format!("查询任务失败：{e}"))),
        };
        if let Some(s) = self.sessions_mut() {
            s.commit = Some(line.clone());
        }
        if done {
            self.watches.remove(pos);
            if !line.0 {
                self.toast_ok("会话提交完成");
            }
            self.backend.call(Tag::SessGet(session.clone()), "sessions.get", json!({"session_id": session}));
            self.backend.call(Tag::SessList, "sessions.list", json!({}));
            self.tree_refresh();
        }
    }

    pub fn render_sessions(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let TabKind::Session(s) = &self.tabs[ix].kind else { return div().into_any_element() };
        let (list, selected, detail, role, input, commit, err, msgs_scroll) = (s.list.clone(), s.selected.clone(), s.detail.clone(), s.role, s.input.clone(), s.commit.clone(), s.err.clone(), s.msgs_scroll.clone());
        let committing = selected.as_ref().is_some_and(|id| self.watches.iter().any(|w| &w.session == id));

        let left = v_flex()
            .w(px(250.))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .h(px(36.))
                    .px_3()
                    .gap_1()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().flex_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme.muted_foreground).child(format!("会话 ({})", list.len())))
                    .child(Button::new("sess-new").icon(IconName::Plus).ghost().xsmall().tooltip("新建会话").on_click(cx.listener(|this, _, _, cx| {
                        this.backend.call(Tag::SessCreate, "sessions.create", json!({}));
                        cx.notify();
                    })))
                    .child(Button::new("sess-refresh").icon(IconName::RefreshCw).ghost().xsmall().tooltip("刷新").on_click(cx.listener(|this, _, _, cx| {
                        this.backend.call(Tag::SessList, "sessions.list", json!({}));
                        cx.notify();
                    }))),
            )
            .child(
                v_flex().id("sess-list").flex_1().overflow_y_scroll().p_1().children(list.into_iter().enumerate().map(|(i, it)| {
                    let on = selected.as_deref() == Some(it.id.as_str());
                    let (id_sel, id_del) = (it.id.clone(), it.id.clone());
                    let group = SharedString::from(format!("sess-{i}"));
                    h_flex()
                        .id(("sess", i))
                        .group(group.clone())
                        .h(px(40.))
                        .px_2()
                        .gap_1()
                        .items_center()
                        .rounded_md()
                        .cursor_pointer()
                        .when(on, |d| d.bg(theme.accent))
                        .hover(|d| d.bg(theme.accent))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().text_sm().font_family(theme.mono_font_family.clone()).child(it.id.clone()))
                                .child(div().truncate().text_xs().text_color(theme.muted_foreground).child(session_subtitle(&it))),
                        )
                        .child(div().invisible().group_hover(group, |s| s.visible()).child(Button::new(("sess-del", i)).icon(IconName::Trash).ghost().xsmall().tooltip("删除会话").on_click(cx.listener(move |this, _, _, cx| {
                            this.modal = Modal::Confirm { text: format!("确定删除会话 {id_del} ？消息和归档都会被删除。"), action: Confirm::DelSession(id_del.clone()) };
                            cx.notify();
                        }))))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.session_select(&id_sel);
                            cx.notify();
                        }))
                })),
            );

        let right = match (&selected, &detail) {
            (None, _) => ui::empty_state(IconName::MessageSquare, "选择或新建一个会话", &err.unwrap_or_else(|| "会话保存多轮消息，commit 后归档并提取长期记忆。".into()), cx)
                .child(Button::new("sess-empty-new").primary().small().icon(IconName::Plus).label("新建会话").on_click(cx.listener(|this, _, _, cx| {
                    this.backend.call(Tag::SessCreate, "sessions.create", json!({}));
                    cx.notify();
                })))
                .into_any_element(),
            (Some(id), None) => ui::empty(format!("加载 {id} …"), cx).into_any_element(),
            (Some(id), Some(d)) => {
                let id = id.clone();
                let msgs: Vec<Value> = d["messages"].as_array().cloned().unwrap_or_default();
                let used_ctx: Vec<String> = d["used_contexts"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                let used_skills: Vec<String> = d["used_skills"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                let (id_add, id_commit) = (id.clone(), id.clone());
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        h_flex()
                            .h(px(36.))
                            .px_3()
                            .gap_3()
                            .items_center()
                            .flex_shrink_0()
                            .border_b_1()
                            .border_color(theme.border)
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).font_family(theme.mono_font_family.clone()).child(id))
                            .child(div().flex_1().truncate().text_xs().text_color(theme.muted_foreground).child(format!("{} · {} 条消息 · 已归档 {} 次", fmt_time(&jstr(d, "created_at")), msgs.len(), ju64(d, "commit_count")))),
                    )
                    .child(
                        v_flex().id("sess-msgs").flex_1().min_h_0().overflow_y_scroll().track_scroll(&msgs_scroll).p_3().gap_2().children(if msgs.is_empty() {
                            vec![div().text_sm().text_color(theme.muted_foreground).child("暂无消息（提交后消息会归档并清空）").into_any_element()]
                        } else {
                            msgs.iter()
                                .map(|m| {
                                    let role = jstr(m, "role");
                                    let color = match role.as_str() {
                                        "user" => theme.primary,
                                        "assistant" => theme.success,
                                        _ => theme.muted_foreground,
                                    };
                                    h_flex()
                                        .gap_3()
                                        .items_start()
                                        .child(div().w(px(76.)).flex_shrink_0().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(color).child(role))
                                        .child(div().flex_1().min_w_0().text_sm().child(message_text(m)))
                                        .into_any_element()
                                })
                                .collect()
                        }),
                    )
                    .when(!used_ctx.is_empty() || !used_skills.is_empty(), |d| {
                        d.child(
                            v_flex()
                                .flex_shrink_0()
                                .px_3()
                                .py_2()
                                .gap_0p5()
                                .border_t_1()
                                .border_color(theme.border)
                                .child(ui::caption("已使用上下文", cx))
                                .children(used_ctx.into_iter().map(|u| div().text_xs().font_family(theme.mono_font_family.clone()).child(u)))
                                .children(used_skills.into_iter().map(|u| div().text_xs().font_family(theme.mono_font_family.clone()).child(format!("skill: {u}")))),
                        )
                    })
                    .child(
                        v_flex()
                            .flex_shrink_0()
                            .p_3()
                            .gap_2()
                            .border_t_1()
                            .border_color(theme.border)
                            .child(h_flex().gap_1().items_center().children(ROLES.iter().enumerate().map(|(i, r)| {
                                ui::toggle(("srole", i), *r, i == role).on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(s) = this.sessions_mut() {
                                        s.role = i;
                                    }
                                    cx.notify();
                                }))
                            })))
                            .child(div().h(px(84.)).child(Editor::new(&input).h_full()))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(Button::new("sess-add").small().outline().icon(IconName::Send).label("添加消息").on_click(cx.listener(move |this, _, _, cx| {
                                        let Some(s) = this.sessions_mut() else { return };
                                        let text = s.input.read(cx).value().trim().to_string();
                                        if text.is_empty() {
                                            return;
                                        }
                                        let role = ROLES[s.role];
                                        this.backend.call(Tag::SessAdd(id_add.clone()), "sessions.add_message", json!({"session_id": id_add, "role": role, "content": text}));
                                    })))
                                    .child(Button::new("sess-commit").small().primary().icon(IconName::Check).label(if committing { "归档中" } else { "提交归档" }).tooltip("把当前消息归档并清空，同时提取长期记忆").disabled(committing || msgs.is_empty()).on_click(cx.listener(move |this, _, _, cx| {
                                        this.backend.call(Tag::SessCommit(id_commit.clone()), "sessions.commit", json!({"session_id": id_commit, "wait": false}));
                                        if let Some(s) = this.sessions_mut() {
                                            s.commit = Some((false, "提交中…".into()));
                                        }
                                        cx.notify();
                                    })))
                                    .when_some(commit, |d, (is_err, m)| d.child(div().flex_1().truncate().text_xs().text_color(if is_err { theme.danger } else { theme.muted_foreground }).child(m))),
                            ),
                    )
                    .into_any_element()
            }
        };
        h_flex().size_full().child(left).child(right).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn message_text_joins_text_parts_and_marks_others() {
        let m = json!({"role": "user", "parts": [{"type": "text", "text": "你好"}, {"type": "context", "uri": "x"}, {"type": "text", "text": "世界"}]});
        assert_eq!(message_text(&m), "你好\n[context]\n世界");
        assert_eq!(message_text(&json!({"content": "纯文本"})), "纯文本");
    }

    // 为什么单独测：会话 id 是随机的 s_<hex>，列表要靠时间排序和显示才分得清。
    // 错了在界面上表现为：新建的会话不在最上面、一堆随机 id 看不出哪个是刚才的对话。
    #[core::prelude::v1::test]
    fn session_list_is_newest_first_with_creation_time() {
        let v = json!([
            {"session_id": "s_aaa", "created_at": "2026-11-20T08:00:00Z", "message_count": 3, "commit_count": 1},
            {"session_id": "s_zzz", "created_at": "2026-11-21T09:30:00Z", "message_count": 0, "commit_count": 0},
            {"session_id": "s_mmm", "created_at": "2026-11-21T07:15:00Z", "message_count": 5, "commit_count": 2},
            {"session_id": "s_old", "message_count": 1, "commit_count": 0}
        ]);
        let l = parse_session_list(&v);
        assert_eq!(l.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["s_zzz", "s_mmm", "s_aaa", "s_old"], "按创建时间从新到旧；缺时间的排最后");
        assert_eq!(l[0].created, "2026-11-21T09:30:00Z");
        assert_eq!((l[2].messages, l[2].commits), (3, 1));
        assert!(parse_session_list(&json!({})).is_empty(), "返回值不是数组时不崩");
    }

    #[core::prelude::v1::test]
    fn session_subtitle_shows_time_and_counts() {
        let it = SessItem { id: "s_x".into(), created: "2026-11-21T09:30:00Z".into(), messages: 3, commits: 1 };
        assert_eq!(session_subtitle(&it), "11-21 09:30 · 3 条消息 · 归档 1 次");
        let it = SessItem { id: "s_x".into(), created: String::new(), messages: 0, commits: 0 };
        assert_eq!(session_subtitle(&it), "0 条消息 · 归档 0 次", "没有创建时间时不显示时间");
    }

    #[core::prelude::v1::test]
    fn extracted_counts_format() {
        assert_eq!(fmt_extracted(&json!({"preferences": 2, "events": 1})), "events 1，preferences 2");
        assert_eq!(fmt_extracted(&json!({})), "0 条");
        assert_eq!(fmt_extracted(&Value::Null), "0 条");
    }
}
