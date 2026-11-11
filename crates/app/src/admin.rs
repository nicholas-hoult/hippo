//! 状态 / 管理标签：system.status 概览、任务列表、重建索引、.hippopack 导出导入、配置展示。

use gpui_kit::component::{
    button::Button,
    input::{Editor, EditorState, InputState},
    *,
};
use gpui_kit::assets::IconName;
use gpui_kit::{prelude::FluentBuilder, *};
use serde_json::{Value, json};

use crate::app::{Workbench, TabKind, new_input};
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
        ("Embedding", s["embedding"].as_str().unwrap_or("-").to_string()),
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
                export_to: new_input(window, cx, "导出到文件，如 /tmp/docs.hippopack", ""),
                import_file: new_input(window, cx, ".hippopack 文件路径", ""),
                import_parent: new_input(window, cx, "导入到 parent", "hippo://resources"),
                force: false,
                msg: None,
            };
            self.push_tab(TabKind::Admin(a));
        }
        self.admin_refresh();
        cx.notify();
    }

    fn admin_refresh(&self) {
        self.request_status();
        self.backend.call(Tag::Tasks, "tasks.list", json!({}));
        self.backend.call(Tag::ConfigGet, "config.get", json!({}));
    }

    pub fn admin_reply(&mut self, tag: Tag, res: Result<Value, String>, window: &mut Window, cx: &mut Context<Self>) {
        let say = |a: &mut AdminTab, ok: &str, res: &Result<Value, String>| {
            a.msg = Some(match res {
                Ok(v) => (false, format!("{ok}：{}", one_line(&v.to_string(), 200))),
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
                    say(a, "重建索引已开始", &res);
                }
                self.admin_refresh();
            }
            Tag::Export => {
                if let Some(a) = self.admin_mut() {
                    say(a, "导出完成", &res);
                }
            }
            Tag::PackImport => {
                let ok = res.is_ok();
                if let Some(a) = self.admin_mut() {
                    say(a, "导入完成", &res);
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
                    .child(Button::new("adm-reindex").small().outline().icon(IconName::Zap).label("重建索引").on_click(cx.listener(|this, _, _, cx| {
                        this.backend.call(Tag::Reindex, "system.reindex", json!({"wait": false}));
                        cx.notify();
                    }))),
            );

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
        let tasks_sec = ui::section("任务", cx).child(v_flex().children(task_rows)).child(ui::caption("仅保存当前进程内的任务记录", cx));

        let pack = ui::section("导出 / 导入 .hippopack", cx)
            .child(ui::field("导出 URI", &export_uri, cx))
            .child(ui::field("导出到", &export_to, cx))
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
                            a.msg = Some((true, "请填写 .hippopack 文件路径".into()));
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
