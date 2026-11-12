//! hippo 桌面客户端：像数据库客户端一样嵌入内核，直连本地数据目录（不走 HTTP）。

mod admin;
mod app;
mod import;
mod memory;
mod menu;
mod modal;
mod search;
mod shots;
mod session;
mod theme;
mod tree;
mod ui;
mod util;
mod viewer;
mod worker;

use gpui_kit::assets::AllAssets;
use gpui_kit::*;

fn main() {
    gpui_kit::application().with_assets(AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        app::bind_keys(cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(size(px(1320.), px(840.)), cx)),
            window_min_size: Some(size(px(960.), px(600.))),
            titlebar: Some(TitlebarOptions { title: Some("Hippo".into()), appears_transparent: true, traffic_light_position: Some(point(px(14.), px(13.))) }),
            ..Default::default()
        };
        let (handle, wb) = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| app::Workbench::new(window, cx))).expect("无法打开窗口");
        if let Ok(dir) = std::env::var("HIPPO_SHOTS") {
            shots::run(handle, wb, dir, cx);
        }
        cx.activate(true);
    });
}
