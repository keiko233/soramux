//! `WorkspaceWindowView`: per-window root view combining `SoramuxTitleBar`,
//! animated `DockArea` (`DockSkin`), drag-tab-outside-window tear-off &
//! cross-window drop combine detection, the Multi-Window Lifecycle Inspector bar,
//! and bottom `StatusBar` dock toggles.

use std::rc::Rc;

use gpui_kit::{
    App, AppContext as _, Bounds, Context, DragMoveEvent, Entity, InteractiveElement as _,
    IntoElement, MouseButton, MouseUpEvent, ParentElement as _, Point, Render, SharedString,
    Styled as _, Subscription, Window,
    component::{
        ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        dock::{ClosePanel, DockArea, DockPlacement, DockSkin, DragPanel, PanelId, ToggleZoom},
        h_flex,
        status_bar::StatusBar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};

use crate::{
    model::MAIN_WINDOW_ID,
    store::WorkbenchStore,
    titlebar::SoramuxTitleBar,
    wm::{WindowCoordinator, collect_dock_panel_ids},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveDragState {
    panel_id: PanelId,
    is_foreign: bool,
    outside_viewport: bool,
}

pub struct WorkspaceWindowView {
    window_id: String,
    store: Entity<WorkbenchStore>,
    coordinator: Entity<WindowCoordinator>,
    title_bar: Entity<SoramuxTitleBar>,
    dock_area: Entity<DockArea>,
    _skin: Rc<DockSkin>,
    active_drag: Option<ActiveDragState>,
    _subscriptions: Vec<Subscription>,
}

impl WorkspaceWindowView {
    pub fn new(
        window_id: String,
        store: Entity<WorkbenchStore>,
        coordinator: Entity<WindowCoordinator>,
        dock_area: Entity<DockArea>,
        skin: Rc<DockSkin>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title_bar = cx.new(|cx| {
            SoramuxTitleBar::new(window_id.clone(), store.clone(), coordinator.clone(), cx)
        });
        let obs_store = cx.observe(&store, |_, _, cx| cx.notify());
        let obs_wm = cx.observe(&coordinator, |_, _, cx| cx.notify());
        let obs_dock = cx.observe(&dock_area, |_, _, cx| cx.notify());

        Self {
            window_id,
            store,
            coordinator,
            title_bar,
            dock_area,
            _skin: skin,
            active_drag: None,
            _subscriptions: vec![obs_store, obs_wm, obs_dock],
        }
    }

    pub fn window_id(&self) -> &str {
        &self.window_id
    }

    pub fn dock_area(&self) -> &Entity<DockArea> {
        &self.dock_area
    }

    pub fn coordinator(&self) -> &Entity<WindowCoordinator> {
        &self.coordinator
    }

    fn on_panel_drag_move(
        &mut self,
        ev: &DragMoveEvent<DragPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel_id = ev.drag(cx).panel();
        let owner_wid = self
            .coordinator
            .read(cx)
            .owner_window_of_panel(panel_id, cx);
        let is_foreign = owner_wid
            .as_deref()
            .is_some_and(|owner| owner != self.window_id);

        let viewport = Bounds::new(Point::default(), window.viewport_size());
        let pos = ev.event.position;
        let outside_viewport = !viewport.contains(&pos);

        if ev.event.pressed_button != Some(MouseButton::Left) {
            let prev = self.active_drag.take();
            if let Some(st) = prev
                && !st.is_foreign
                && st.outside_viewport
            {
                let coord = self.coordinator.clone();
                let wid = self.window_id.clone();
                cx.stop_active_drag(window);
                WindowCoordinator::complete_drag_outside_window(
                    &coord,
                    wid.as_str(),
                    st.panel_id,
                    pos,
                    window,
                    cx,
                );
            }
            cx.notify();
            return;
        }

        let next = Some(ActiveDragState {
            panel_id,
            is_foreign,
            outside_viewport,
        });
        if self.active_drag != next {
            self.active_drag = next;
            cx.notify();
        }
    }

    fn on_any_mouse_up(&mut self, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if ev.button != MouseButton::Left {
            return;
        }
        let Some(drag_state) = self.active_drag.take() else {
            return;
        };
        let viewport = Bounds::new(Point::default(), window.viewport_size());
        let inside = viewport.contains(&ev.position);
        let coord = self.coordinator.clone();
        let wid = self.window_id.clone();

        if drag_state.is_foreign && inside {
            WindowCoordinator::complete_cross_window_drop(
                &coord,
                &wid,
                drag_state.panel_id,
                window,
                cx,
            );
        } else if !drag_state.is_foreign && !inside {
            WindowCoordinator::complete_drag_outside_window(
                &coord,
                &wid,
                drag_state.panel_id,
                ev.position,
                window,
                cx,
            );
        }
        cx.notify();
    }

    fn on_mouse_up_out(&mut self, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag_state) = self.active_drag.take() else {
            return;
        };
        if !drag_state.is_foreign {
            let coord = self.coordinator.clone();
            let wid = self.window_id.clone();
            WindowCoordinator::complete_drag_outside_window(
                &coord,
                &wid,
                drag_state.panel_id,
                ev.position,
                window,
                cx,
            );
        }
        cx.notify();
    }

    fn on_root_drop_panel(
        &mut self,
        drag: &DragPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_drag = None;
        let panel_id = drag.panel();
        let coord = self.coordinator.clone();
        let wid = self.window_id.clone();
        WindowCoordinator::complete_cross_window_drop(&coord, &wid, panel_id, window, cx);
        cx.notify();
    }

    fn render_drag_feedback_banner(&self, cx: &App) -> Option<gpui_kit::Stateful<gpui_kit::Div>> {
        let st = self.active_drag?;
        if st.is_foreign && !st.outside_viewport {
            let key = self
                .coordinator
                .read(cx)
                .panel_by_id(st.panel_id)
                .map_or_else(|| "panel".to_owned(), |p| p.panel_key(cx));
            return Some(
                h_flex()
                    .id("cross-window-drop-banner")
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .items_center()
                    .justify_center()
                    .bg(cx.theme().primary)
                    .text_xs()
                    .font_semibold()
                    .text_color(cx.theme().primary_foreground)
                    .child(format!(
                        "↙ Release inside `{}` to combine incoming `{key}` panel into this DockArea",
                        self.window_id
                    )),
            );
        }
        if !st.is_foreign && st.outside_viewport {
            let key = self
                .coordinator
                .read(cx)
                .panel_by_id(st.panel_id)
                .map_or_else(|| "panel".to_owned(), |p| p.panel_key(cx));
            return Some(
                h_flex()
                    .id("tearoff-drag-banner")
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .items_center()
                    .justify_center()
                    .bg(cx.theme().warning)
                    .text_xs()
                    .font_semibold()
                    .text_color(cx.theme().warning_foreground)
                    .child(format!(
                        "↗ Release outside window to tear off `{key}` into an independent OS window"
                    )),
            );
        }
        None
    }

    fn render_lifecycle_inspector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (snapshots, policy, self_drawn, has_main) = {
            let wm = self.coordinator.read(cx);
            let self_drawn = wm
                .window_record(&self.window_id)
                .is_none_or(|r| r.self_drawn_controls);
            (
                wm.window_snapshots(cx),
                wm.close_policy(),
                self_drawn,
                wm.has_main_window(),
            )
        };

        v_flex()
            .id("lifecycle-inspector-drawer")
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(format!(
                                        "Multi-Window Lifecycle Coordinator · {} Active Window(s)",
                                        snapshots.len()
                                    )),
                            )
                            .child(
                                Button::new("btn-close-policy-toggle")
                                    .xsmall()
                                    .outline()
                                    .label(format!("Main Close: {}", policy.label()))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.coordinator
                                            .update(cx, |wm, cx| wm.toggle_close_policy(cx));
                                    })),
                            )
                            .child(
                                Button::new("btn-toggle-csd")
                                    .xsmall()
                                    .ghost()
                                    .label(if self_drawn {
                                        "CSD Controls: Self-Drawn"
                                    } else {
                                        "CSD Controls: Hidden/Native"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let wid = this.window_id.clone();
                                        this.coordinator.update(cx, |wm, cx| {
                                            wm.toggle_self_drawn_controls(&wid, cx);
                                        });
                                    })),
                            ),
                    )
                    .child(
                        Button::new("btn-close-inspector")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let wid = this.window_id.clone();
                                this.coordinator.update(cx, |wm, cx| {
                                    wm.toggle_lifecycle_inspector(&wid, cx);
                                });
                            })),
                    ),
            )
            .child(v_flex().gap_1().children(snapshots.into_iter().map(|snap| {
                let row_wid = snap.window_id.clone();
                let is_this = row_wid == self.window_id;
                let is_pop = row_wid != MAIN_WINDOW_ID;
                let panels_txt = if snap.panel_keys.is_empty() {
                    "(empty)".to_owned()
                } else {
                    snap.panel_keys.join(", ")
                };
                let binding_txt = if snap.follow_active_session {
                    format!("🔗 Follow ({})", snap.session_id)
                } else {
                    format!("📌 Pinned ({})", snap.session_id)
                };

                let coord_pin = self.coordinator.clone();
                let wid_pin = row_wid.clone();
                let coord_dock = self.coordinator.clone();
                let wid_dock = row_wid.clone();
                let coord_close = self.coordinator.clone();
                let wid_close = row_wid.clone();

                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(if is_this {
                        cx.theme().primary
                    } else {
                        cx.theme().border
                    })
                    .bg(cx.theme().background)
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(format!("{} (`{row_wid}`)", snap.badge)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("Panels: [{panels_txt}]")),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .when(is_pop, |btns| {
                                btns.child(
                                    Button::new(SharedString::from(format!("insp-pin-{wid_pin}")))
                                        .xsmall()
                                        .ghost()
                                        .label(binding_txt.clone())
                                        .on_click(move |_, _, cx| {
                                            coord_pin.update(cx, |wm, cx| {
                                                wm.toggle_window_session_pin(&wid_pin, cx);
                                            });
                                        }),
                                )
                            })
                            .when(is_pop && has_main, |btns| {
                                btns.child(
                                    Button::new(SharedString::from(format!(
                                        "insp-redock-{wid_dock}"
                                    )))
                                    .xsmall()
                                    .outline()
                                    .label("↙ Dock to Main")
                                    .on_click(
                                        move |_, window, cx| {
                                            let pids = coord_dock
                                                .read(cx)
                                                .window_record(&wid_dock)
                                                .map(|r| {
                                                    collect_dock_panel_ids(r.dock_area.read(cx))
                                                })
                                                .unwrap_or_default();
                                            for pid in pids {
                                                WindowCoordinator::transfer_panel(
                                                    &coord_dock,
                                                    &wid_dock,
                                                    MAIN_WINDOW_ID,
                                                    pid,
                                                    window,
                                                    cx,
                                                );
                                            }
                                        },
                                    ),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!("insp-close-{wid_close}")))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Close)
                                    .label("Close")
                                    .on_click(move |_, window, cx| {
                                        WindowCoordinator::request_close_window(
                                            &coord_close,
                                            &wid_close,
                                            window,
                                            cx,
                                        );
                                    }),
                            ),
                    )
            })))
    }
}

impl Render for WorkspaceWindowView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let inspector_open = self
            .coordinator
            .read(cx)
            .window_record(&self.window_id)
            .is_some_and(|r| r.inspector_open);

        let effective_sid = self
            .coordinator
            .read(cx)
            .effective_session_for_window(&self.window_id, cx);
        let (toast, pending_asks, has_left, has_bottom, has_right) = {
            let s = self.store.read(cx);
            let area = self.dock_area.read(cx);
            (
                s.status_toast().to_owned(),
                s.pending_asks().len(),
                area.has_dock(DockPlacement::Left),
                area.has_dock(DockPlacement::Bottom),
                area.has_dock(DockPlacement::Right),
            )
        };

        let drag_banner = self.render_drag_feedback_banner(cx);
        let foreign_hover = self
            .active_drag
            .is_some_and(|st| st.is_foreign && !st.outside_viewport);

        let mut bar = StatusBar::new();
        if has_left {
            bar = bar.left(
                Button::new("toggle-left-dock")
                    .ghost()
                    .xsmall()
                    .icon(IconName::PanelLeft)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.dock_area.update(cx, |area, cx| {
                            area.toggle_dock(DockPlacement::Left, window, cx);
                        });
                    })),
            );
        }
        if has_bottom {
            bar = bar.left(
                Button::new("toggle-bottom-dock")
                    .ghost()
                    .xsmall()
                    .icon(IconName::PanelBottom)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.dock_area.update(cx, |area, cx| {
                            area.toggle_dock(DockPlacement::Bottom, window, cx);
                        });
                    })),
            );
        }
        bar = bar.left(
            div()
                .px_1p5()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("Session: {effective_sid}")),
        );
        if pending_asks > 0 {
            bar = bar.left(
                div()
                    .px_1p5()
                    .text_xs()
                    .font_semibold()
                    .text_color(cx.theme().warning)
                    .child(format!("⚠ {pending_asks} AskHuman pending")),
            );
        }
        bar = bar.child(
            div()
                .px_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .truncate()
                .child(toast),
        );
        if has_right {
            bar = bar.child(
                Button::new("toggle-right-dock")
                    .ghost()
                    .xsmall()
                    .icon(IconName::PanelRight)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.dock_area.update(cx, |area, cx| {
                            area.toggle_dock(DockPlacement::Right, window, cx);
                        });
                    })),
            );
        }

        div()
            .id(SharedString::from(format!("workspace-{}", self.window_id)))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .when(foreign_hover, |el| {
                el.border_2().border_color(cx.theme().primary)
            })
            .on_drag_move(cx.listener(Self::on_panel_drag_move))
            .on_drop(cx.listener(Self::on_root_drop_panel))
            .capture_any_mouse_up(cx.listener(Self::on_any_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up_out))
            .child(self.title_bar.clone())
            .when_some(drag_banner, |el, banner| el.child(banner))
            .when(inspector_open, |el| {
                el.child(self.render_lifecycle_inspector(cx))
            })
            .child(div().flex_1().min_h_0().child(self.dock_area.clone()))
            .child(bar)
    }
}

pub fn bind_workspace_keys(cx: &mut App) {
    cx.bind_keys([
        gpui_kit::KeyBinding::new("shift-escape", ToggleZoom, None),
        gpui_kit::KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-w"
            } else {
                "ctrl-w"
            },
            ClosePanel,
            None,
        ),
    ]);
}
