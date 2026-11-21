//! 状态 / 管理标签：system.status 概览、任务列表、重建索引、.hippack 导出导入、配置展示。

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    input::{Editor, EditorState, InputState},
    *,
};
use gpui_kit::assets::IconName;
use gpui_kit::{prelude::FluentBuilder, *};
use serde_json::{Value, json};

use crate::app::{Confirm, Modal, Workbench, TabKind, new_input};
use crate::ui;
use crate::util::{fmt_size, fmt_time, jstr, one_line};
use crate::worker::Tag;

pub struct AdminTab {
    pub tasks: Vec<Value>,
    pub config: Entity<EditorState>,
    pub export_uri: Entity<InputState>,
    pub export_to: Entity<InputState>,
    pub import_file: Entity<InputState>,
    pub import_parent: Entity<InputState>,
    pub force: bool,
    pub msg: Option<(bool, String)>,
}

fn raw(v: &Value) -> String {
    one_line(&v.to_string(), 200)
}

pub fn export_message(v: &Value) -> String {
    match (v["file"].as_str(), v["nodes"].as_u64()) {
        (Some(f), Some(n)) => format!("已导出 {n} 个节点到 {f}"),
        _ => format!("导出完成：{}", raw(v)),
    }
}

pub fn import_message(v: &Value) -> String {
    match (v["root_uri"].as_str(), v["files"].as_u64()) {
        (Some(u), Some(n)) => format!("已导入 {n} 个文件到 {u}"),
        _ => format!("导入完成：{}", raw(v)),
    }
}

pub fn reindex_message(v: &Value) -> String {
    match (v["status"].as_str(), v["reindexed"].as_u64()) {
        (Some("accepted"), _) => "重建索引已在后台开始，进度见下方「任务」".to_string(),
        (_, Some(n)) => format!("已重建 {n} 个文件的索引"),
        _ => format!("重建索引：{}", raw(v)),
    }
}

pub fn reindex_confirm_text() -> &'static str {
    "重建索引会丢弃全部向量，并按当前 embedding 重新计算。文件很多或使用本地模型时可能需要几分钟，期间检索结果可能不完整。确定继续？"
}

pub fn tasks_empty_text() -> &'static str {
    "暂无任务。导入、重建索引、提交归档等后台操作会出现在这里"
}

/// 概览里要显示的 (标签, 值)；纯函数，方便测试
pub fn status_items(s: &Value) -> Vec<(&'static str, String)> {
    let n = |k: &str| s[k].as_u64().map(|v| v.to_string()).unwrap_or_else(|| "-".into());
    vec![
        ("文件数", n("files")),
        ("目录数", n("dirs")),
        ("向量数", n("vectors")),
        ("记忆文件", n("memories")),
        ("关联数", n("relations")),
        ("占用", s["bytes"].as_u64().map(fmt_size).unwrap_or_else(|| "-".into())),
        ("Embedding", crate::util::embedding_label(s)),
        ("VLM", if s["vlm"].as_bool().unwrap_or(false) { "已配置" } else { "未配置" }.to_string()),
        ("运行中任务", n("running_tasks")),
        ("账户 / 用户", format!("{} / {} ({})", s["account"].as_str().unwrap_or("-"), s["user"].as_str().unwrap_or("-"), s["role"].as_str().unwrap_or("-"))),
        ("版本", s["version"].as_str().unwrap_or("-").to_string()),
    ]
}

impl Workbench {
    pub fn admin_mut(&mut self) -> Option<&mut AdminTab> {
        self.tabs.iter_mut().find_map(|t| match &mut t.kind {
            TabKind::Admin(a) => Some(a),
            _ => None,
        })
    }

    pub fn open_admin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| matches!(t.kind, TabKind::Admin(_))) {
            self.active = ix;
        } else {
            let config = cx.new(|cx| EditorState::new(window, cx).soft_wrap(true));
            let a = AdminTab {
                tasks: vec![],
                config,
                export_uri: new_input(window, cx, "要导出的 URI，如 hippo://resources/docs", "hippo://resources"),
                export_to: new_input(window, cx, "导出到文件，如 /tmp/docs.hippack", ""),
                import_file: new_input(window, cx, ".hippack 文件路径", ""),
                import_parent: new_input(window, cx, "导入到 parent", "hippo://resources"),
                force: false,
                msg: None,
            };
            self.push_tab(TabKind::Admin(a));
        }
        self.admin_refresh();
        cx.notify();
    }

    /// 选 .hippack 文件，填进「导入文件」
    fn pick_pack_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("选择要导入的 .hippack 文件".into()) });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| this.set_admin_input(true, &p.to_string_lossy(), window, cx));
            }
        })
        .detach();
    }

    /// 选导出目标（系统保存框），填进「导出到」；默认放在用户主目录，文件名按导出的目录名起
    fn pick_export_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (name, dir) = match self.admin_mut() {
            Some(a) => {
                let uri = a.export_uri.read(cx).value().trim().to_string();
                (format!("{}.hippack", crate::util::base_name(&uri)), std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir))
            }
            None => return,
        };
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(p))) = rx.await {
                let _ = this.update_in(cx, |this, window, cx| this.set_admin_input(false, &p.to_string_lossy(), window, cx));
            }
        })
        .detach();
    }

    fn set_admin_input(&mut self, import: bool, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(a) = self.admin_mut() {
            let input = if import { a.import_file.clone() } else { a.export_to.clone() };
            input.update(cx, |i, cx| i.set_value(value.to_string(), window, cx));
        }
        cx.notify();
    }

    fn admin_refresh(&self) {
        self.request_status();
        self.backend.call(Tag::Tasks, "tasks.list", json!({}));
        self.backend.call(Tag::ConfigGet, "config.get", json!({}));
    }

    pub fn admin_reply(&mut self, tag: Tag, res: Result<Value, String>, window: &mut Window, cx: &mut Context<Self>) {
        let say = |a: &mut AdminTab, fmt: fn(&Value) -> String, res: &Result<Value, String>| {
            a.msg = Some(match res {
                Ok(v) => (false, fmt(v)),
                Err(e) => (true, format!("失败：{e}")),
            })
        };
        match tag {
            Tag::Status => {
                if let Ok(v) = res {
                    self.status = Some(v);
                }
            }
            Tag::Tasks => {
                if let (Some(a), Ok(v)) = (self.admin_mut(), res) {
                    a.tasks = v.as_array().cloned().unwrap_or_default();
                }
            }
            Tag::ConfigGet => {
                if let Some(a) = self.admin_mut() {
                    let text = match res {
                        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
                        Err(e) => format!("读取配置失败：{e}"),
                    };
                    let c = a.config.clone();
                    c.update(cx, |e, cx| e.set_value(text, window, cx));
                }
            }
            Tag::Reindex => {
                if let Some(a) = self.admin_mut() {
                    say(a, reindex_message, &res);
                }
                self.admin_refresh();
            }
            Tag::Export => {
                if let Some(a) = self.admin_mut() {
                    say(a, export_message, &res);
                }
            }
            Tag::PackImport => {
                let ok = res.is_ok();
                if let Some(a) = self.admin_mut() {
                    say(a, import_message, &res);
                }
                if ok {
                    self.tree_refresh();
                }
            }
            _ => {}
        }
        cx.notify();
    }

    pub fn render_admin(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let TabKind::Admin(a) = &self.tabs[ix].kind else { return div().into_any_element() };
        let (tasks, config, force, msg) = (a.tasks.clone(), a.config.clone(), a.force, a.msg.clone());
        let (export_uri, export_to, import_file, import_parent) = (a.export_uri.clone(), a.export_to.clone(), a.import_file.clone(), a.import_parent.clone());
        let items = self.status.as_ref().map(status_items).unwrap_or_default();

        let stats = ui::section("概览", cx)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x_6()
                    .gap_y_2()
                    .children(items.into_iter().map(|(k, v)| v_flex().min_w(px(110.)).child(ui::caption(k, cx)).child(div().text_sm().font_family(theme.mono_font_family.clone()).child(v)))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("adm-refresh").small().outline().icon(IconName::RefreshCw).label("刷新").on_click(cx.listener(|this, _, _, cx| {
                        this.admin_refresh();
                        cx.notify();
                    })))
                    .child(Button::new("adm-reindex").small().outline().icon(IconName::Zap).label("重建索引").tooltip("丢弃全部向量并按当前 embedding 重新计算").on_click(cx.listener(|this, _, _, cx| {
                        this.modal = Modal::Confirm {
                            text: reindex_confirm_text().into(),
                            action: Confirm::Reindex,
                        };
                        cx.notify();
                    }))),
            );

        let task_count = tasks.len();
        let task_rows = tasks.into_iter().take(30).enumerate().map(|(i, t)| {
            let status = jstr(&t, "status");
            let color = match status.as_str() {
                "done" => theme.success,
                "failed" => theme.danger,
                _ => theme.warning,
            };
            let detail = if status == "failed" { jstr(&t, "error") } else { one_line(&t["result"].to_string(), 90) };
            h_flex()
                .id(("task", i))
                .gap_3()
                .h(px(24.))
                .items_center()
                .text_xs()
                .child(div().w(px(110.)).truncate().child(jstr(&t, "kind")))
                .child(div().w(px(52.)).text_color(color).child(status))
                .child(div().w(px(140.)).text_color(theme.muted_foreground).child(fmt_time(&jstr(&t, "updated_at"))))
                .child(div().flex_1().truncate().text_color(theme.muted_foreground).child(detail))
        });
        let no_tasks = task_count == 0;
        let tasks_sec = ui::section("任务", cx)
            .child(v_flex().children(task_rows))
            .when(no_tasks, |d| d.child(div().text_sm().text_color(theme.muted_foreground).child(tasks_empty_text())))
            .child(ui::caption("仅保存当前进程内的任务记录", cx));

        let pack = ui::section("导出 / 导入 .hippack", cx)
            .child(ui::field("导出 URI", &export_uri, cx))
            .child(ui::field("导出到", &export_to, cx))
            .child(div().child(Button::new("adm-export-pick").small().ghost().icon(IconName::FolderOpen).label("选择保存位置…").on_click(cx.listener(|this, _, w, cx| this.pick_export_target(w, cx)))))
            .child(div().child(Button::new("adm-export").small().outline().icon(IconName::Download).label("导出").on_click(cx.listener(|this, _, _, cx| {
                let Some(a) = this.admin_mut() else { return };
                let (uri, to) = (a.export_uri.read(cx).value().trim().to_string(), a.export_to.read(cx).value().trim().to_string());
                if uri.is_empty() || to.is_empty() {
                    a.msg = Some((true, "请填写导出 URI 和目标文件".into()));
                } else {
                    this.backend.call(Tag::Export, "pack.export", json!({"uri": uri, "to": to}));
                }
                cx.notify();
            }))))
            .child(div().h(px(1.)).bg(theme.border))
            .child(ui::field("导入文件", &import_file, cx))
            .child(div().child(Button::new("adm-import-pick").small().ghost().icon(IconName::FolderOpen).label("选择 .hippack 文件…").on_click(cx.listener(|this, _, w, cx| this.pick_pack_file(w, cx)))))
            .child(ui::field("导入到 parent", &import_parent, cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(ui::toggle("adm-force", "覆盖已存在 (force)", force).on_click(cx.listener(|this, _, _, cx| {
                        if let Some(a) = this.admin_mut() {
                            a.force = !a.force;
                        }
                        cx.notify();
                    })))
                    .child(Button::new("adm-import").small().outline().icon(IconName::Upload).label("导入").on_click(cx.listener(|this, _, _, cx| {
                        let Some(a) = this.admin_mut() else { return };
                        let (file, parent, force) = (a.import_file.read(cx).value().trim().to_string(), a.import_parent.read(cx).value().trim().to_string(), a.force);
                        if file.is_empty() {
                            a.msg = Some((true, "请填写 .hippack 文件路径".into()));
                        } else {
                            this.backend.call(Tag::PackImport, "pack.import", json!({"file_path": file, "parent": parent, "force": force}));
                        }
                        cx.notify();
                    }))),
            )
            .when_some(msg, |d, (err, m)| d.child(div().text_xs().text_color(if err { theme.danger } else { theme.success }).child(m)));

        let cfg = ui::section("配置（api_key 已遮罩）", cx).child(div().h(px(280.)).child(Editor::new(&config).h_full().readonly(true).font_family(theme.mono_font_family.clone()).text_size(theme.mono_font_size)));

        h_flex()
            .size_full()
            .gap_3()
            .p_3()
            .items_start()
            .child(v_flex().id("adm-left").flex_1().min_w_0().h_full().overflow_y_scroll().gap_3().child(stats).child(tasks_sec))
            .child(v_flex().id("adm-right").flex_1().min_w_0().h_full().overflow_y_scroll().gap_3().child(pack).child(cfg))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 为什么单独测：管理操作的结果是用户确认「到底做成了没有、做了多少」的唯一依据。
    // 错了在界面上表现为：满屏原始 JSON 看不懂；重建索引点了没反应不知道是否已开始。
    #[core::prelude::v1::test]
    fn operation_messages_are_human_readable() {
        assert_eq!(export_message(&json!({"file": "/tmp/docs.hippack", "nodes": 4})), "已导出 4 个节点到 /tmp/docs.hippack");
        assert_eq!(import_message(&json!({"root_uri": "hippo://resources/kb", "files": 12})), "已导入 12 个文件到 hippo://resources/kb");
        assert!(reindex_message(&json!({"status": "accepted", "task_id": "task_1"})).contains("任务"), "后台开始：指向任务列表");
        assert_eq!(reindex_message(&json!({"reindexed": 41})), "已重建 41 个文件的索引");
        // 字段缺失时退回原始内容，不能丢信息
        assert!(export_message(&json!({"odd": 1})).contains("odd"));
        assert!(import_message(&json!("plain")).contains("plain"));
    }

    #[core::prelude::v1::test]
    fn empty_tasks_text_says_what_will_show_up() {
        assert!(tasks_empty_text().contains("导入") && tasks_empty_text().contains("重建索引"));
    }

    #[core::prelude::v1::test]
    fn status_items_format() {
        let s = json!({"files": 12, "dirs": 3, "vectors": 40, "bytes": 2048, "embedding": "hash-512", "vlm": false, "running_tasks": 1, "account": "default", "user": "default", "role": "root", "version": "0.1.0", "memories": 2, "relations": 0});
        let items = status_items(&s);
        let get = |k: &str| items.iter().find(|(l, _)| *l == k).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("文件数"), "12");
        assert_eq!(get("占用"), "2.0 KB");
        assert_eq!(get("VLM"), "未配置");
        assert_eq!(get("账户 / 用户"), "default / default (root)");
        assert_eq!(status_items(&json!({}))[0].1, "-");
    }
}
