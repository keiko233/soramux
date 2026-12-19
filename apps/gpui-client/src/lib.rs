//! Pure-Rust GPU-accelerated Soramux desktop workbench built on `longbridge/gpui-kit` `1.0.0`.

extern crate gpui_kit as gpui;

pub mod demo;
pub mod model;
pub mod panels;
pub mod pty;
pub mod store;
pub mod titlebar;
pub mod wm;
pub mod workspace;

use gpui_kit::{
    AnyWindowHandle, App, Entity, Task,
    component::theme::{Theme, ThemeMode},
};

use crate::{store::WorkbenchStore, wm::WindowCoordinator, workspace::WorkspaceWindowView};

/// Initializes `gpui_kit`, defaults to Dark workbench theme, binds dock shortcuts,
/// starts `WorkbenchStore` + `WindowCoordinator`, and opens the `"main"` window.
pub fn boot_workbench(
    force_demo: bool,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<WorkspaceWindowView>)>> {
    gpui_kit::init(cx);
    Theme::change(ThemeMode::Dark, None, cx);
    workspace::bind_workspace_keys(cx);

    let store = WorkbenchStore::init_global(force_demo, cx);
    let coordinator = WindowCoordinator::init_global(store, cx);
    WindowCoordinator::open_main_window(&coordinator, cx)
}
