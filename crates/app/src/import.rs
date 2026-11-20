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
            name: new_input(window, cx, "名称（可选，留空自动命名）", ""),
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
        if let Err(m) = validate_import(f.mode, &path, &name, &text) {
            f.msg = Some((true, m.into()));
            return;
        }
        let (op, args): (&'static str, Value) = match f.mode {
            ImportMode::Path => ("resources.add", json!({"path": path, "parent": parent, "reason": reason, "name": name, "wait": true})),
            // 名称留空时内核按正文自动命名
            ImportMode::Text => ("resources.add", json!({"text": text, "name": name, "parent": parent, "reason": reason, "wait": true})),
            ImportMode::Skill => ("skills.add", json!({"data": if path.is_empty() { text } else { path }})),
        };
        f.running = true;
        f.msg = Some((false, "导入中，可能需要几十秒（生成摘要与向量）…".into()));
        self.backend.call(Tag::Import { parent }, op, args);
        cx.notify();
    }

    /// 弹出系统的文件选择框（文件或目录），选好后填进路径框
    fn pick_import_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: true, multiple: false, prompt: Some("选择要导入的文件或目录".into()) });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| this.set_import_path(&p.to_string_lossy(), window, cx));
            }
        })
        .detach();
    }

    fn set_import_path(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Modal::Import(f) = &mut self.modal {
            f.mode = if f.mode == ImportMode::Text { ImportMode::Path } else { f.mode };
            f.path.update(cx, |i, cx| i.set_value(path.to_string(), window, cx));
            f.msg = None;
        }
        cx.notify();
    }

    /// 把文件 / 目录从 Finder 拖进窗口：打开导入对话框并填好路径，用户确认后再导入
    pub fn import_dropped(&mut self, paths: &[std::path::PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let Some(first) = paths.first() else { return };
        if !matches!(self.modal, Modal::Import(_)) {
            self.open_import(window, cx);
        }
        self.set_import_path(&first.to_string_lossy(), window, cx);
        if paths.len() > 1
            && let Modal::Import(f) = &mut self.modal
        {
            f.msg = Some((false, format!("一次只能导入一个文件或目录，已取第一个（共拖入 {} 个）", paths.len())));
        }
    }

    pub fn import_reply(&mut self, parent: &str, res: Result<Value, String>) {
        match res {
            Ok(v) => {
                let msg = done_message(&v, parent);
                self.modal = Modal::None;
                if v["files"].as_u64() == Some(0) {
                    self.toast_err(msg);
                } else {
                    self.toast_ok(msg);
                }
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
            .when(mode != ImportMode::Text, |d| {
                d.child(ui::field(if mode == ImportMode::Skill { "SKILL.md 路径或目录（留空则用下方文本）" } else { "路径或 URL" }, &path, cx)).child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(Button::new("imp-pick").small().icon(IconName::FolderOpen).label("选择文件或目录…").on_click(cx.listener(|this, _, w, cx| this.pick_import_path(w, cx))))
                        .child(div().text_xs().text_color(theme.muted_foreground).child("也可以把文件或目录直接拖进窗口")),
                )
            })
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

/// 提交前的校验；返回要显示给用户的提示。
/// 粘贴文本时名称可以留空：内核会按正文自动命名（重名自动加序号），不该让用户多填一项
pub fn validate_import(mode: ImportMode, path: &str, name: &str, text: &str) -> Result<(), &'static str> {
    let _ = name;
    match mode {
        ImportMode::Path if path.is_empty() => Err("请填写路径或 URL，或点「选择…」"),
        ImportMode::Text if text.trim().is_empty() => Err("请粘贴要导入的文本"),
        ImportMode::Skill if path.is_empty() && text.trim().is_empty() => Err("请填写 SKILL.md 路径 / 目录，或粘贴全文"),
        _ => Ok(()),
    }
}

/// 导入成功后的提示：带上导入了几个文件，用户才知道目录里到底进来多少
pub fn done_message(v: &Value, parent: &str) -> String {
    let uri = v["root_uri"].as_str().or_else(|| v["uri"].as_str()).unwrap_or(parent);
    match v["files"].as_u64() {
        Some(0) => format!("没有可导入的文本文件：{uri}（空文件、二进制、隐藏文件会被跳过）"),
        Some(n) if n > 1 => format!("导入完成：{uri}（{n} 个文件）"),
        _ => format!("导入完成：{uri}"),
    }
}

// 为什么单独测：导入是用户第一次接触产品的动作。名称多余的必填项会让人以为「粘贴文本」坏了；
// 成功提示不说文件数，导入整个目录后用户无从确认有没有漏。
#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn pasted_text_does_not_require_a_name() {
        assert!(validate_import(ImportMode::Text, "", "", "一段文字").is_ok(), "名称留空应放行，由内核自动命名");
        assert!(validate_import(ImportMode::Text, "", "note.md", "   \n").is_err(), "只有空白不算文本");
        assert!(validate_import(ImportMode::Path, "", "x", "").is_err());
        assert!(validate_import(ImportMode::Path, "/tmp/a.md", "", "").is_ok());
        assert!(validate_import(ImportMode::Skill, "", "", "---\nname: x\n---").is_ok(), "技能可以只粘贴全文");
        assert!(validate_import(ImportMode::Skill, "/skills/x", "", "").is_ok());
        assert!(validate_import(ImportMode::Skill, "", "", "").is_err());
    }

    #[core::prelude::v1::test]
    fn done_message_reports_how_many_files_came_in() {
        let m = |v: Value| done_message(&v, "hippo://resources");
        assert_eq!(m(serde_json::json!({"root_uri": "hippo://resources/kb", "files": 12})), "导入完成：hippo://resources/kb（12 个文件）");
        assert_eq!(m(serde_json::json!({"root_uri": "hippo://resources/a.md", "files": 1})), "导入完成：hippo://resources/a.md");
        assert_eq!(m(serde_json::json!({"uri": "hippo://agent/default/skills/x", "files": 2})), "导入完成：hippo://agent/default/skills/x（2 个文件）");
        assert!(m(serde_json::json!({"root_uri": "hippo://resources/empty", "files": 0})).contains("没有可导入"), "目录里一个文件都没导进来时要明说，不能报「完成」");
        assert_eq!(m(serde_json::json!({})), "导入完成：hippo://resources", "缺字段时退回 parent");
    }
}
