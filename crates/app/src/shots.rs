//! 调试用：`HIPPO_SHOTS=<目录>` 时，自动驱动各个页面并用 gpui 的离屏渲染逐屏存 PNG，然后退出。
//! 走 Metal 离屏纹理，不需要「屏幕录制」权限，也不依赖窗口是否在前台。

use crate::app::Workbench;
use gpui_kit::*;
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
        wait(3500).await;
        shot("01-welcome", cx);
        // 展开树
        for uri in ["hippo://resources", "hippo://resources/guide"] {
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
        let _ = cx.update_window(window, |_, window, cx| wb.update(cx, |w, cx| w.open_viewer("hippo://resources/guide/intro.md", window, cx)));
        wait(1500).await;
        shot("02-viewer", cx);
        let _ = cx.update_window(window, |_, window, cx| wb.update(cx, |w, cx| w.open_search(window, cx)));
        wait(800).await;
        shot("03-search-empty", cx);
        let _ = cx.update_window(window, |_, window, cx| {
            wb.update(cx, |w, cx| {
                if let Some(s) = w.search_mut() {
                    let q = s.query.clone();
                    q.update(cx, |i, cx| i.set_value("怎么部署", window, cx));
                }
                w.run_search(cx);
            })
        });
        wait(2000).await;
        shot("04-search-result", cx);
        let _ = cx.update_window(window, |_, window, cx| wb.update(cx, |w, cx| w.open_sessions(window, cx)));
        wait(1200).await;
        shot("05-sessions", cx);
        let _ = cx.update_window(window, |_, window, cx| wb.update(cx, |w, cx| w.open_memory(window, cx)));
        wait(1200).await;
        shot("06-memory", cx);
        let _ = cx.update_window(window, |_, window, cx| wb.update(cx, |w, cx| w.open_admin(window, cx)));
        wait(1500).await;
        shot("07-admin", cx);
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
