//! 导入对话框：资源（路径 / URL / 粘贴文本）与技能。内核调用在后台线程里等待完成，界面不卡。

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    input::{Editor, EditorState, InputState},
    *,
};
use gpui_kit::assets::IconName;
use gpui_kit::{prelude::FluentBuilder, *};
use serde_json::{Value, json};

use crate::app::{Workbench, Modal, new_editor, new_input};
use crate::ui;
use crate::worker::Tag;

#[derive(Clone, Copy, PartialEq)]
pub enum ImportMode {
    Path,
    Text,
    Skill,
}

pub struct ImportForm {
    pub mode: ImportMode,
    pub path: Entity<InputState>,
    pub name: Entity<InputState>,
    pub parent: Entity<InputState>,
    pub reason: Entity<InputState>,
    pub text: Entity<EditorState>,
    pub running: bool,
    pub msg: Option<(bool, String)>,
}

impl Workbench {
    pub fn open_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_import_at("hippo://resources", window, cx);
    }

    /// 打开导入对话框，并把目标 parent 预填成 `parent`（右键「导入到此处」用）
    pub fn open_import_at(&mut self, parent: &str, window: &mut Window, cx: &mut Context<Self>) {
        let form = ImportForm {
            mode: ImportMode::Path,
            path: new_input(window, cx, "本地路径（文件 / 目录）或 http(s):// URL", ""),
            name: new_input(window, cx, "名称（粘贴文本时必填，如 note.md）", ""),
            parent: new_input(window, cx, "目标 parent", parent),
            reason: new_input(window, cx, "导入原因（可选）", ""),
            text: new_editor(window, cx, "粘贴文本；技能模式下粘贴 SKILL.md 全文"),
            running: false,
            msg: None,
        };
        self.modal = Modal::Import(Box::new(form));
        cx.notify();
    }

    fn submit_import(&mut self, cx: &mut Context<Self>) {
        let Modal::Import(f) = &mut self.modal else { return };
        if f.running {
            return;
        }
        let (path, name, parent, reason) = (f.path.read(cx).value().trim().to_string(), f.name.read(cx).value().trim().to_string(), f.parent.read(cx).value().trim().to_string(), f.reason.read(cx).value().trim().to_string());
        let text = f.text.read(cx).value().to_string();
        let parent = if parent.is_empty() { "hippo://resources".to_string() } else { parent };
        let (op, args): (&'static str, Value) = match f.mode {
            ImportMode::Path => {
                if path.is_empty() {
                    f.msg = Some((true, "请填写路径或 URL".into()));
                    return;
                }
                ("resources.add", json!({"path": path, "parent": parent, "reason": reason, "name": name, "wait": true}))
            }
            ImportMode::Text => {
                if text.trim().is_empty() || name.is_empty() {
                    f.msg = Some((true, "粘贴文本模式需要填写名称和文本".into()));
                    return;
                }
                ("resources.add", json!({"text": text, "name": name, "parent": parent, "reason": reason, "wait": true}))
            }
            ImportMode::Skill => {
                let data = if path.is_empty() { text } else { path };
                if data.trim().is_empty() {
                    f.msg = Some((true, "请填写 SKILL.md 路径 / 目录，或粘贴全文".into()));
                    return;
                }
                ("skills.add", json!({"data": data}))
            }
        };
        f.running = true;
        f.msg = Some((false, "导入中，可能需要几十秒（生成摘要与向量）…".into()));
        self.backend.call(Tag::Import { parent }, op, args);
        cx.notify();
    }

    pub fn import_reply(&mut self, parent: &str, res: Result<Value, String>) {
        match res {
            Ok(v) => {
                let uri = v["root_uri"].as_str().or_else(|| v["uri"].as_str()).unwrap_or(parent).to_string();
                self.modal = Modal::None;
                self.toast_ok(format!("导入完成：{uri}"));
                self.tree_refresh();
                self.tree_reload_dir(parent);
            }
            Err(e) => {
                if let Modal::Import(f) = &mut self.modal {
                    f.running = false;
                    f.msg = Some((true, format!("导入失败：{e}")));
                } else {
                    self.toast_err(format!("导入失败：{e}"));
                }
            }
        }
    }

    pub fn render_import(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Modal::Import(f) = &self.modal else { return div() };
        let theme = cx.theme().clone();
        let (mode, running, msg) = (f.mode, f.running, f.msg.clone());
        let (path, name, parent, reason, text) = (f.path.clone(), f.name.clone(), f.parent.clone(), f.reason.clone(), f.text.clone());
        let modes = [(ImportMode::Path, "路径 / URL"), (ImportMode::Text, "粘贴文本"), (ImportMode::Skill, "技能")];
        let body = v_flex()
            .p_5()
            .gap_3()
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("导入"))
            .child(h_flex().gap_1().children(modes.into_iter().enumerate().map(|(i, (m, label))| {
                ui::toggle(("imode", i), label, m == mode).on_click(cx.listener(move |this, _, _, cx| {
                    if let Modal::Import(f) = &mut this.modal {
                        f.mode = m;
                        f.msg = None;
                    }
                    cx.notify();
                }))
            })))
            .when(mode != ImportMode::Text, |d| d.child(ui::field(if mode == ImportMode::Skill { "SKILL.md 路径或目录（留空则用下方文本）" } else { "路径或 URL" }, &path, cx)))
            .when(mode != ImportMode::Path, |d| d.child(div().h(px(150.)).child(Editor::new(&text).h_full())))
            .when(mode != ImportMode::Skill, |d| d.child(h_flex().gap_3().child(ui::field("目标 parent", &parent, cx)).child(ui::field("名称", &name, cx))).child(ui::field("原因", &reason, cx)))
            .when_some(msg, |d, (err, m)| d.child(div().text_sm().text_color(if err { theme.danger } else { theme.muted_foreground }).child(m)))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .pt_1()
                    .child(Button::new("imp-cancel").ghost().small().label("关闭").on_click(cx.listener(|this, _, _, cx| {
                        this.modal = Modal::None;
                        cx.notify();
                    })))
                    .child(Button::new("imp-ok").primary().small().icon(IconName::Upload).label(if running { "导入中…" } else { "导入" }).disabled(running).on_click(cx.listener(|this, _, _, cx| this.submit_import(cx)))),
            );
        ui::overlay(600., body, cx)
    }
}
