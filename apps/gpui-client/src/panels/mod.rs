//! Dockable GPUI Kit 1.0 workspace panels (`Sessions`, `Transcript`, `Changes`,
//! `Editor`, `Terminal`, and `Context`) with multi-window toolbar & menu hooks
//! (`↗ Pop`, `↙ Main` / `⇄ POP-OUT #K`, and per-window session pin resolution).

pub mod changes;
pub mod context;
pub mod editor;
pub mod sessions;
pub mod terminal;
pub mod transcript;

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    App, Global, IntoElement, ParentElement as _, SharedString, Styled as _, Window,
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::PanelId,
        h_flex,
        menu::{PopupMenu, PopupMenuItem},
    },
    div,
};

use crate::{
    model::{MAIN_WINDOW_ID, PanelKind, format_panel_tab_title},
    store::WorkbenchStore,
};

/// Read-only snapshot of one open workspace OS window for cross-window menus & `ContextPanel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowOverviewSnapshot {
    pub window_id: String,
    pub badge: String,
    pub session_id: String,
    pub follow_active_session: bool,
    pub panel_keys: Vec<String>,
}

type PopoutHandler = Rc<dyn Fn(String, PanelId, &mut Window, &mut App)>;
type TransferHandler = Rc<dyn Fn(String, String, PanelId, &mut Window, &mut App)>;
type SnapshotProvider = Rc<dyn Fn(&App) -> Vec<WindowOverviewSnapshot>>;

/// Bridge registered in `App` by `WindowCoordinator` so panels can trigger multi-window
/// pop-out & sibling-transfer actions directly from `DockSkin`'s tab-group toolbar and menu.
#[derive(Clone)]
pub struct PanelWindowBridge {
    pub snapshots: SnapshotProvider,
    pub on_popout: PopoutHandler,
    pub on_transfer: TransferHandler,
}

impl Global for PanelWindowBridge {}

impl PanelWindowBridge {
    pub fn try_get(cx: &App) -> Option<Self> {
        cx.try_global::<Self>().cloned()
    }

    pub fn window_session_id(window_id: &str, cx: &App) -> String {
        if let Some(bridge) = Self::try_get(cx)
            && let Some(win) = (bridge.snapshots)(cx)
                .into_iter()
                .find(|w| w.window_id == window_id)
        {
            return win.session_id;
        }
        WorkbenchStore::global(cx)
            .read(cx)
            .active_session_id()
            .to_owned()
    }

    pub fn is_pinned_secondary(window_id: &str, cx: &App) -> bool {
        if window_id == MAIN_WINDOW_ID {
            return false;
        }
        Self::try_get(cx)
            .and_then(|bridge| {
                (bridge.snapshots)(cx)
                    .into_iter()
                    .find(|w| w.window_id == window_id)
            })
            .is_some_and(|w| !w.follow_active_session)
    }

    pub fn all_windows(cx: &App) -> Vec<WindowOverviewSnapshot> {
        Self::try_get(cx)
            .map(|b| (b.snapshots)(cx))
            .unwrap_or_default()
    }
}

/// Per-panel identity & dynamic window-host slot shared by all 6 panel types.
/// When a live `Entity<P>` is torn off or transferred to another OS window, calling
/// `set_window_id(...)` retargets its session binding & toolbar actions with zero remount!
#[derive(Clone)]
pub struct PanelSlotMeta {
    panel_key: String,
    kind: PanelKind,
    window_id: Rc<RefCell<String>>,
}

impl PanelSlotMeta {
    pub fn new(
        panel_key: impl Into<String>,
        kind: PanelKind,
        window_id: impl Into<String>,
    ) -> Self {
        Self {
            panel_key: panel_key.into(),
            kind,
            window_id: Rc::new(RefCell::new(window_id.into())),
        }
    }

    pub fn panel_key(&self) -> &str {
        &self.panel_key
    }

    pub fn kind(&self) -> PanelKind {
        self.kind
    }

    pub fn window_id(&self) -> String {
        self.window_id.borrow().clone()
    }

    pub fn set_window_id(&self, next_window_id: impl Into<String>) {
        *self.window_id.borrow_mut() = next_window_id.into();
    }

    pub fn render_tab_title(&self, cx: &App) -> impl IntoElement {
        let changed = WorkbenchStore::global(cx).read(cx).git_files().len();
        let title = format_panel_tab_title(&self.panel_key, changed);
        h_flex()
            .items_center()
            .gap_1p5()
            .child(
                Icon::new(self.kind.icon())
                    .xsmall()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(div().text_xs().child(title))
    }

    pub fn tab_short_name(&self, cx: &App) -> SharedString {
        let changed = WorkbenchStore::global(cx).read(cx).git_files().len();
        SharedString::from(format_panel_tab_title(&self.panel_key, changed))
    }

    /// Standard multi-window toolbar buttons (`↗ Pop` + `↙ Main` / `⇄ POP-OUT #K`)
    /// injected into every `DockSkin` tab-group header.
    pub fn build_toolbar_buttons(&self, panel_id: PanelId, cx: &App) -> Option<Vec<Button>> {
        let bridge = PanelWindowBridge::try_get(cx)?;
        let snapshots = (bridge.snapshots)(cx);
        let cur_wid = self.window_id();
        let cur_panel_count = snapshots
            .iter()
            .find(|w| w.window_id == cur_wid)
            .map_or(1, |w| w.panel_keys.len());

        let mut buttons = Vec::new();

        if cur_panel_count > 1 {
            let pop_cb = bridge.on_popout.clone();
            let src_wid = cur_wid.clone();
            let btn_id = SharedString::from(format!("pop-panel-{cur_wid}-{}", self.panel_key));
            buttons.push(
                Button::new(btn_id)
                    .ghost()
                    .xsmall()
                    .icon(IconName::ExternalLink)
                    .label("Pop")
                    .on_click(move |_, window, cx| {
                        pop_cb(src_wid.clone(), panel_id, window, cx);
                    }),
            );
        }

        for target in snapshots.into_iter().filter(|w| w.window_id != cur_wid) {
            if cur_wid == MAIN_WINDOW_ID && cur_panel_count <= 1 {
                continue;
            }
            let transfer_cb = bridge.on_transfer.clone();
            let src_wid = cur_wid.clone();
            let dst_wid = target.window_id.clone();
            let label = if dst_wid == MAIN_WINDOW_ID {
                SharedString::from("↙ Main")
            } else {
                SharedString::from(format!("⇄ {}", target.badge))
            };
            let btn_id =
                SharedString::from(format!("send-to-{dst_wid}-{cur_wid}-{}", self.panel_key));
            buttons.push(Button::new(btn_id).ghost().xsmall().label(label).on_click(
                move |_, window, cx| {
                    transfer_cb(src_wid.clone(), dst_wid.clone(), panel_id, window, cx);
                },
            ));
        }

        (!buttons.is_empty()).then_some(buttons)
    }

    /// Standard multi-window entries appended to `DockSkin`'s `⋯` tab-group menu.
    pub fn build_dropdown_menu(
        &self,
        mut menu: PopupMenu,
        panel_id: PanelId,
        cx: &App,
    ) -> PopupMenu {
        let Some(bridge) = PanelWindowBridge::try_get(cx) else {
            return menu;
        };
        let snapshots = (bridge.snapshots)(cx);
        let cur_wid = self.window_id();
        let cur_panel_count = snapshots
            .iter()
            .find(|w| w.window_id == cur_wid)
            .map_or(1, |w| w.panel_keys.len());

        if cur_panel_count > 1 {
            let pop_cb = bridge.on_popout.clone();
            let src_wid = cur_wid.clone();
            menu = menu.item(
                PopupMenuItem::new("Pop Out Panel to New Window")
                    .icon(IconName::ExternalLink)
                    .on_click(move |_, window, cx| {
                        pop_cb(src_wid.clone(), panel_id, window, cx);
                    }),
            );
        }

        let others: Vec<_> = snapshots
            .into_iter()
            .filter(|w| w.window_id != cur_wid)
            .collect();
        if !others.is_empty() && !(cur_wid == MAIN_WINDOW_ID && cur_panel_count <= 1) {
            menu = menu.separator();
            for target in others {
                let transfer_cb = bridge.on_transfer.clone();
                let src_wid = cur_wid.clone();
                let dst_wid = target.window_id.clone();
                let text = format!("Move Panel to {} ({dst_wid})", target.badge);
                menu = menu.item(PopupMenuItem::new(text).on_click(move |_, window, cx| {
                    transfer_cb(src_wid.clone(), dst_wid.clone(), panel_id, window, cx);
                }));
            }
        }
        menu
    }
}
