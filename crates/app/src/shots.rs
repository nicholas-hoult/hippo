//! 调试用：`HIPPO_SHOTS=<目录>` 时，自动驱动各个页面并用 gpui 的离屏渲染逐屏存 PNG，然后退出。
//! 走 Metal 离屏纹理，不需要「屏幕录制」权限，也不依赖窗口是否在前台。

use crate::app::Workbench;
use gpui_kit::*;
use serde_json::json;
use std::time::Duration;

pub fn run(window: AnyWindowHandle, wb: Entity<Workbench>, dir: String, cx: &mut App) {
    cx.spawn(async move |cx| {
        let _ = std::fs::create_dir_all(&dir);
        let exec = cx.background_executor().clone();
        let wait = move |ms: u64| exec.timer(Duration::from_millis(ms));
        let shot = |name: &str, cx: &mut AsyncApp| {
            let path = format!("{dir}/{name}.png");
            match cx.update_window(window, |_, window, _| capture(window, &path)) {
                Ok(Ok(())) => eprintln!("截图 {path}"),
                Ok(Err(e)) => eprintln!("截图失败 {name}: {e}"),
                Err(e) => eprintln!("窗口不可用 {name}: {e}"),
            }
        };
        // 合成右键：先移动鼠标让 hitbox 命中，再按下右键（右键菜单是鼠标事件，只能这样触发）
        let right_click = |x: f32, y: f32, cx: &mut AsyncApp| {
            let pos = point(px(x), px(y));
            let _ = cx.update_window(window, |_, window, cx| {
                window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position: pos, pressed_button: None, modifiers: Modifiers::default() }), cx);
                window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Right, position: pos, modifiers: Modifiers::default(), click_count: 1, first_mouse: false }), cx);
            });
        };
        // 点一下空白处关掉菜单
        let dismiss = |cx: &mut AsyncApp| {
            let pos = point(px(900.), px(780.));
            let _ = cx.update_window(window, |_, window, cx| {
                window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position: pos, modifiers: Modifiers::default(), click_count: 1, first_mouse: false }), cx);
            });
        };
        wait(3500).await;
        shot("01-welcome", cx);
        // 展开树
        for uri in ["hippo://resources", "hippo://resources/docs"] {
            let u = uri.to_string();
            let _ = cx.update_window(window, |_, _, cx| {
                wb.update(cx, |w, cx| {
                    if let Some(n) = w.tree.find(&u).cloned() {
                        w.tree_toggle(&n);
                    }
                    cx.notify();
                })
            });
            wait(1200).await;
        }
        let _ = cx.update_window(window, |_, window, cx| wb.update(cx, |w, cx| w.open_viewer("hippo://resources/docs/a.md", window, cx)));
        wait(1500).await;
        shot("02-viewer", cx);
        // 目录树行右键（第 2 行：resources 目录；侧栏标题 38 + 树头 38 + 每行 26）
        right_click(120., 38. + 38. + 26. + 13., cx);
        wait(600).await;
        shot("09-menu-tree-dir", cx);
        dismiss(cx);
        wait(300).await;
        // 文件行右键（第 4 行：a.md）
        right_click(120., 38. + 38. + 26. * 3. + 13., cx);
        wait(600).await;
        shot("11-menu-tree-file", cx);
        dismiss(cx);
        wait(300).await;
        // 标签页右键，并点「复制 URI」验证动作真的执行（应出现"已复制 URI"提示）
        right_click(364., 56., cx);
        wait(600).await;
        shot("10-menu-tab", cx);
        let click = |x: f32, y: f32, cx: &mut AsyncApp| {
            let pos = point(px(x), px(y));
            let _ = cx.update_window(window, |_, window, cx| {
                window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position: pos, pressed_button: None, modifiers: Modifiers::default() }), cx);
                window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position: pos, modifiers: Modifiers::default(), click_count: 1, first_mouse: false }), cx);
                window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position: pos, modifiers: Modifiers::default(), click_count: 1 }), cx);
            });
        };
        click(419., 110., cx);
        wait(500).await;
        shot("12-copy-toast", cx);
        dismiss(cx);
        wait(300).await;
        // 键盘在目录树里连续下移 30 行：选中行应被滚进视野（需要数据里文件够多，超出一屏）
        let _ = cx.update_window(window, |_, _, cx| {
            wb.update(cx, |w, cx| {
                for _ in 0..30 {
                    w.tree_key_step(1, cx);
                }
            })
        });
        wait(800).await;
        shot("14-tree-keyboard-scroll", cx);
        // 把文件拖进窗口（合成 Entered / Pending / Submit 三段真实的拖放事件）：应弹出导入对话框并填好路径
        let drop_dir = std::env::temp_dir().join("hippo-drop-demo");
        let _ = std::fs::create_dir_all(&drop_dir);
        let drop_file = drop_dir.join("拖入的笔记.md");
        let _ = std::fs::write(&drop_file, "# 拖入的笔记\n这是从 Finder 拖进来的文件");
        let pos = point(px(900.), px(500.));
        let paths = ExternalPaths(std::iter::once(drop_file.clone()).collect());
        for ev in [FileDropEvent::Entered { position: pos, paths }, FileDropEvent::Pending { position: pos }, FileDropEvent::Submit { position: pos }] {
            let _ = cx.update_window(window, |_, window, cx| window.dispatch_event(PlatformInput::FileDrop(ev), cx));
            wait(150).await;
        }
        wait(600).await;
        let state = cx.update_window(window, |_, _, cx| {
            let w = wb.read(cx);
            match &w.modal {
                crate::app::Modal::Import(f) => Some(f.path.read(cx).value().to_string()),
                _ => None,
            }
        });
        eprintln!("拖入后：导入对话框路径 = {:?}", state.ok().flatten());
        shot("15-drop-import", cx);
        let _ = cx.update_window(window, |_, _, cx| wb.update(cx, |w, cx| { w.modal = crate::app::Modal::None; cx.notify(); }));
        wait(300).await;
        let _ = cx.update_window(window, |_, window, cx| wb.update(cx, |w, cx| w.open_search(window, cx)));
        wait(800).await;
        shot("03-search-empty", cx);
        let _ = cx.update_window(window, |_, window, cx| {
            wb.update(cx, |w, cx| {
                if let Some(s) = w.search_mut() {
                    let q = s.query.clone();
                    q.update(cx, |i, cx| i.set_value("怎么加速相似度搜索", window, cx));
                }
                w.run_search(cx);
            })
        });
        wait(2000).await;
        shot("04-search-result", cx);
        // Ctrl+Tab / Ctrl+Shift+Tab 走真实按键派发：此时有两个标签（a.md、检索），当前在检索（1）
        let active = |cx: &mut AsyncApp| cx.update_window(window, |_, _, cx| wb.read(cx).active).unwrap_or(99);
        let press = |keys: &'static str, cx: &mut AsyncApp| {
            let k = Keystroke::parse(keys).unwrap();
            let _ = cx.update_window(window, |_, window, cx| window.dispatch_keystroke(k, cx));
        };
        let start = active(cx);
        press("ctrl-shift-tab", cx);
        wait(300).await;
        let prev = active(cx);
        press("ctrl-tab", cx);
        wait(300).await;
        let next = active(cx);
        press("ctrl-tab", cx);
        wait(300).await;
        let next2 = active(cx);
        press("ctrl-shift-tab", cx);
        wait(300).await;
        eprintln!("切标签：起始 {start}；ctrl-shift-tab → {prev}；ctrl-tab → {next}；ctrl-tab → {next2}；ctrl-shift-tab → {}", active(cx));
        // 没有结果时的提示：grep 模式搜一个不存在的词
        let _ = cx.update_window(window, |_, window, cx| {
            wb.update(cx, |w, cx| {
                if let Some(s) = w.search_mut() {
                    s.mode = crate::search::Mode::Grep;
                    let q = s.query.clone();
                    q.update(cx, |i, cx| i.set_value("绝对不存在的词zzqq", window, cx));
                }
                w.run_search(cx);
            })
        });
        wait(1500).await;
        shot("04b-search-empty", cx);
        let _ = cx.update_window(window, |_, window, cx| {
            wb.update(cx, |w, cx| {
                if let Some(s) = w.search_mut() {
                    s.mode = crate::search::Mode::Find;
                    let q = s.query.clone();
                    q.update(cx, |i, cx| i.set_value("怎么加速相似度搜索", window, cx));
                }
                w.run_search(cx);
            })
        });
        wait(1500).await;
        // 检索结果行右键（结果表第一行）
        right_click(400., 310., cx);
        wait(600).await;
        shot("13-menu-search", cx);
        dismiss(cx);
        wait(300).await;
        let _ = cx.update_window(window, |_, window, cx| wb.update(cx, |w, cx| w.open_sessions(window, cx)));
        wait(1200).await;
        // 选中消息最多的会话：消息区应自动滚到最新一条（第 40 条）
        let _ = cx.update_window(window, |_, _, cx| wb.update(cx, |w, cx| { w.session_select("长对话"); cx.notify(); }));
        wait(1500).await;
        shot("05-sessions", cx);
        let _ = cx.update_window(window, |_, window, cx| wb.update(cx, |w, cx| w.open_memory(window, cx)));
        wait(1200).await;
        shot("06-memory", cx);
        // 提取预览：填一段对话，触发 memories.preview（没配 VLM 时按规则提取）
        let _ = cx.update_window(window, |_, window, cx| {
            wb.update(cx, |w, cx| {
                if let Some(m) = w.memory_mut() {
                    let input = m.preview_in.clone();
                    input.update(cx, |e, cx| e.set_value("user: 我喜欢喝不加糖的美式咖啡，我叫小明，住在北京\nassistant: 好的，记住了", window, cx));
                }
                w.backend.call(crate::worker::Tag::MemPreview, "memories.preview", json!({"messages": [
                    {"role": "user", "content": "我喜欢喝不加糖的美式咖啡，我叫小明，住在北京"},
                    {"role": "assistant", "content": "好的，记住了"}]}));
            })
        });
        wait(1500).await;
        shot("06b-memory-preview", cx);
        let _ = cx.update_window(window, |_, window, cx| wb.update(cx, |w, cx| w.open_admin(window, cx)));
        wait(1500).await;
        shot("07-admin", cx);
        // 重建索引要先确认
        let _ = cx.update_window(window, |_, _, cx| wb.update(cx, |w, cx| {
            w.modal = crate::app::Modal::Confirm { text: crate::admin::reindex_confirm_text().into(), action: crate::app::Confirm::Reindex };
            cx.notify();
        }));
        wait(500).await;
        shot("07b-admin-reindex-confirm", cx);
        let _ = cx.update_window(window, |_, _, cx| wb.update(cx, |w, cx| { w.modal = crate::app::Modal::None; cx.notify(); }));
        wait(300).await;
        let _ = cx.update_window(window, |_, window, cx| wb.update(cx, |w, cx| w.open_import(window, cx)));
        wait(800).await;
        shot("08-import", cx);
        cx.update(|cx| cx.quit());
    })
    .detach();
}

/// 抓本进程自己窗口的像素（CGWindowListCreateImage 抓自己的窗口不需要「屏幕录制」权限）。
#[cfg(target_os = "macos")]
fn capture(window: &mut Window, path: &str) -> Result<(), String> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::{CString, c_void};
    type Id = *mut c_void;

    #[repr(C)]
    struct CGPoint { x: f64, y: f64 }
    #[repr(C)]
    struct CGSize { w: f64, h: f64 }
    #[repr(C)]
    struct CGRect { origin: CGPoint, size: CGSize }

    #[link(name = "objc")]
    unsafe extern "C" {
        fn sel_registerName(name: *const std::ffi::c_char) -> Id;
        fn objc_msgSend();
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCreateImage(rect: CGRect, list_option: u32, window_id: u32, image_option: u32) -> *mut c_void;
    }
    #[link(name = "ImageIO", kind = "framework")]
    unsafe extern "C" {
        fn CGImageDestinationCreateWithURL(url: *const c_void, ty: *const c_void, count: usize, opts: *const c_void) -> *mut c_void;
        fn CGImageDestinationAddImage(dest: *mut c_void, image: *mut c_void, props: *const c_void);
        fn CGImageDestinationFinalize(dest: *mut c_void) -> bool;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(alloc: *const c_void, buf: *const u8, len: isize, is_dir: bool) -> *const c_void;
        fn CFStringCreateWithCString(alloc: *const c_void, s: *const std::ffi::c_char, enc: u32) -> *const c_void;
        fn CFRelease(o: *const c_void);
    }

    let RawWindowHandle::AppKit(h) = window.window_handle().map_err(|e| e.to_string())?.as_raw() else {
        return Err("不是 AppKit 窗口".into());
    };
    unsafe {
        let send: *const () = objc_msgSend as *const ();
        let msg_id: unsafe extern "C" fn(Id, Id) -> Id = std::mem::transmute(send);
        let msg_int: unsafe extern "C" fn(Id, Id) -> isize = std::mem::transmute(send);
        let view = h.ns_view.as_ptr();
        let ns_window = msg_id(view, sel_registerName(c"window".as_ptr()));
        if ns_window.is_null() {
            return Err("view 还没挂到 NSWindow".into());
        }
        let number = msg_int(ns_window, sel_registerName(c"windowNumber".as_ptr()));
        // CGRectNull + IncludingWindow + BoundsIgnoreFraming|BestResolution
        let null = CGRect { origin: CGPoint { x: f64::INFINITY, y: f64::INFINITY }, size: CGSize { w: 0.0, h: 0.0 } };
        let img = CGWindowListCreateImage(null, 8, number as u32, 1 | 8);
        if img.is_null() {
            return Err("CGWindowListCreateImage 返回空".into());
        }
        let cpath = CString::new(path).map_err(|e| e.to_string())?;
        let url = CFURLCreateFromFileSystemRepresentation(std::ptr::null(), cpath.as_ptr() as *const u8, path.len() as isize, false);
        let uti = CFStringCreateWithCString(std::ptr::null(), c"public.png".as_ptr(), 0x0800_0100);
        let dest = CGImageDestinationCreateWithURL(url, uti, 1, std::ptr::null());
        if dest.is_null() {
            return Err("创建 PNG 目标失败".into());
        }
        CGImageDestinationAddImage(dest, img, std::ptr::null());
        let ok = CGImageDestinationFinalize(dest);
        CFRelease(dest);
        CFRelease(uti);
        CFRelease(url);
        if ok { Ok(()) } else { Err("写 PNG 失败".into()) }
    }
}

#[cfg(not(target_os = "macos"))]
fn capture(_window: &mut Window, _path: &str) -> Result<(), String> {
    Err("仅支持 macOS".into())
}
