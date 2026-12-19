//! Desktop binary entrypoint for `soramux-gpui-client`.

use gpui_kit::assets::Assets;
use soramux_gpui_client::{boot_workbench, wm::WindowCoordinator};

fn main() {
    let force_demo = std::env::args().any(|arg| arg == "--demo" || arg == "--showcase")
        || std::env::var("SORAMUX_DEMO").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    gpui_kit::application().with_assets(Assets).run(move |cx| {
        let task = boot_workbench(force_demo, cx);
        cx.spawn(async move |cx| {
            if let Ok((handle, _)) = task.await {
                let _ = handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    cx.activate(true);
                });
            }
        })
        .detach();

        cx.on_window_closed(|cx, _| {
            let remaining =
                WindowCoordinator::try_global(cx).map_or(0, |coord| coord.read(cx).window_count());
            if remaining == 0 && cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    });
}
