//! Self-drawn custom `TitleBar` built on `gpui_kit::component::TitleBar` with
//! OS-native window dragging, double-click maximize, Linux/Windows CSD window
//! controls, multi-pane preset & `+Save` snapshot selector, multi-instance panel
//! spawner, per-window session pinning, and Dark/Light theme switching.

use gpui_kit::{
    Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, TaskExt as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, IconName, Sizable as _, StyledExt as _, TitleBar,
        button::{Button, ButtonVariants as _},
        h_flex,
        theme::{Theme, ThemeMode},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    model::{ConnectionMode, MAIN_WINDOW_ID, PanelKind, WorkspacePreset},
    store::WorkbenchStore,
    wm::{WindowCoordinator, collect_dock_panel_ids},
};

pub struct SoramuxTitleBar {
    window_id: String,
    store: Entity<WorkbenchStore>,
    coordinator: Entity<WindowCoordinator>,
    _subscriptions: Vec<Subscription>,
}

impl SoramuxTitleBar {
    pub fn new(
        window_id: impl Into<String>,
        store: Entity<WorkbenchStore>,
        coordinator: Entity<WindowCoordinator>,
        cx: &mut Context<Self>,
    ) -> Self {
        let obs_store = cx.observe(&store, |_, _, cx| cx.notify());
        let obs_wm = cx.observe(&coordinator, |_, _, cx| cx.notify());
        Self {
            window_id: window_id.into(),
            store,
            coordinator,
            _subscriptions: vec![obs_store, obs_wm],
        }
    }

    fn render_main_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (active_preset, active_saved, saved_names, total_windows, secondary_count) = {
            let wm = self.coordinator.read(cx);
            (
                wm.active_preset(),
                wm.active_saved_layout().map(str::to_owned),
                wm.saved_layouts()
                    .iter()
                    .map(|s| s.name.clone())
                    .collect::<Vec<_>>(),
                wm.window_count(),
                wm.secondary_window_count(),
            )
        };
        let is_streaming = self.store.read(cx).is_demo_streaming();

        h_flex()
            .items_center()
            .gap_1()
            .children(WorkspacePreset::ALL.into_iter().map(|preset| {
                let is_active = active_saved.is_none() && active_preset == preset;
                let coord = self.coordinator.clone();
                Button::new(preset.element_id())
                    .xsmall()
                    .map(|b| if is_active { b.primary() } else { b.ghost() })
                    .label(preset.label())
                    .on_click(move |_, window, cx| {
                        WindowCoordinator::apply_preset(&coord, preset, window, cx);
                    })
            }))
            .children(saved_names.into_iter().enumerate().map(|(ix, name)| {
                let is_active = active_saved.as_deref() == Some(name.as_str());
                let coord = self.coordinator.clone();
                let target_name = name.clone();
                let btn_id = SharedString::from(format!("saved-layout-{ix}"));
                Button::new(btn_id)
                    .xsmall()
                    .map(|b| if is_active { b.primary() } else { b.outline() })
                    .label(name)
                    .on_click(move |_, window, cx| {
                        WindowCoordinator::restore_saved_layout(&coord, &target_name, window, cx);
                    })
            }))
            .child(
                Button::new("btn-save-layout")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Plus)
                    .label("Save")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.coordinator
                            .update(cx, |wm, cx| wm.save_current_main_layout(cx));
                    })),
            )
            .child(div().h(px(14.0)).w(px(1.0)).mx_0p5().bg(cx.theme().border))
            .children(PanelKind::SPAWNABLE.into_iter().map(|kind| {
                let coord = self.coordinator.clone();
                let wid = self.window_id.clone();
                let btn_id = SharedString::from(format!("spawn-{}", kind.slug()));
                Button::new(btn_id)
                    .xsmall()
                    .ghost()
                    .label(kind.short_spawn_label())
                    .on_click(move |_, window, cx| {
                        WindowCoordinator::spawn_panel_in_window(&coord, &wid, kind, window, cx);
                    })
            }))
            .child({
                let coord = self.coordinator.clone();
                Button::new("btn-new-window")
                    .xsmall()
                    .outline()
                    .icon(IconName::ExternalLink)
                    .label("Window")
                    .on_click(move |_, window, cx| {
                        WindowCoordinator::spawn_new_popout_window(
                            &coord,
                            PanelKind::Terminal,
                            window,
                            cx,
                        );
                    })
            })
            .child(
                Button::new("btn-lifecycle-inspector")
                    .xsmall()
                    .ghost()
                    .icon(IconName::LayoutDashboard)
                    .label(format!("Windows ({total_windows})"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let wid = this.window_id.clone();
                        this.coordinator
                            .update(cx, |wm, cx| wm.toggle_lifecycle_inspector(&wid, cx));
                    })),
            )
            .when(secondary_count > 0, |row| {
                let coord = self.coordinator.clone();
                row.child(
                    Button::new("btn-gather-all")
                        .xsmall()
                        .outline()
                        .label(format!("↙ Gather ({secondary_count})"))
                        .on_click(move |_, window, cx| {
                            WindowCoordinator::gather_all_popouts_to_main(&coord, window, cx);
                        }),
                )
            })
            .child(
                Button::new("btn-demo-stream")
                    .xsmall()
                    .map(|b| {
                        if is_streaming {
                            b.primary()
                        } else {
                            b.outline()
                        }
                    })
                    .label(if is_streaming {
                        "⚡ Streaming"
                    } else {
                        "⚡ 120Hz"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.start_demo_stream(cx));
                    })),
            )
            .child(
                Button::new("btn-reconnect-uds")
                    .xsmall()
                    .ghost()
                    .icon(IconName::RefreshCw)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.reconnect_daemon(cx));
                    })),
            )
    }

    fn render_popout_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (follow_main, effective_sid, has_main, total_windows) = {
            let wm = self.coordinator.read(cx);
            let follow = wm
                .window_record(&self.window_id)
                .is_none_or(|r| r.follow_active_session);
            (
                follow,
                wm.effective_session_for_window(&self.window_id, cx),
                wm.has_main_window(),
                wm.window_count(),
            )
        };

        let pin_label = if follow_main {
            format!("🔗 Follow ({effective_sid})")
        } else {
            format!("📌 Pinned ({effective_sid})")
        };

        h_flex()
            .items_center()
            .gap_1()
            .child(
                Button::new("btn-popout-pin")
                    .xsmall()
                    .map(|b| if follow_main { b.ghost() } else { b.primary() })
                    .label(pin_label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let wid = this.window_id.clone();
                        this.coordinator
                            .update(cx, |wm, cx| wm.toggle_window_session_pin(&wid, cx));
                    })),
            )
            .child(
                Button::new("btn-popout-cycle-session")
                    .xsmall()
                    .ghost()
                    .label("↻ Session")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let wid = this.window_id.clone();
                        this.coordinator
                            .update(cx, |wm, cx| wm.cycle_window_pinned_session(&wid, cx));
                    })),
            )
            .children(
                [
                    PanelKind::Transcript,
                    PanelKind::Changes,
                    PanelKind::Terminal,
                ]
                .into_iter()
                .map(|kind| {
                    let coord = self.coordinator.clone();
                    let wid = self.window_id.clone();
                    let btn_id =
                        SharedString::from(format!("popout-spawn-{}-{}", wid, kind.slug()));
                    Button::new(btn_id)
                        .xsmall()
                        .ghost()
                        .label(kind.short_spawn_label())
                        .on_click(move |_, window, cx| {
                            WindowCoordinator::spawn_panel_in_window(
                                &coord, &wid, kind, window, cx,
                            );
                        })
                }),
            )
            .when(!has_main, |row| {
                let coord = self.coordinator.clone();
                row.child(
                    Button::new("btn-reopen-main")
                        .xsmall()
                        .primary()
                        .label("⌂ Reopen Main")
                        .on_click(move |_, _, cx| {
                            WindowCoordinator::open_main_window(&coord, cx).detach_and_log_err(cx);
                        }),
                )
            })
            .when(has_main, |row| {
                let coord = self.coordinator.clone();
                let wid = self.window_id.clone();
                row.child(
                    Button::new("btn-dock-window-to-main")
                        .xsmall()
                        .outline()
                        .label("↙ Dock All to Main")
                        .on_click(move |_, window, cx| {
                            let pids = coord
                                .read(cx)
                                .window_record(&wid)
                                .map(|r| collect_dock_panel_ids(r.dock_area.read(cx)))
                                .unwrap_or_default();
                            for pid in pids {
                                WindowCoordinator::transfer_panel(
                                    &coord,
                                    &wid,
                                    MAIN_WINDOW_ID,
                                    pid,
                                    window,
                                    cx,
                                );
                            }
                        }),
                )
            })
            .child(
                Button::new("btn-lifecycle-inspector")
                    .xsmall()
                    .ghost()
                    .icon(IconName::LayoutDashboard)
                    .label(format!("Windows ({total_windows})"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let wid = this.window_id.clone();
                        this.coordinator
                            .update(cx, |wm, cx| wm.toggle_lifecycle_inspector(&wid, cx));
                    })),
            )
    }
}

impl Render for SoramuxTitleBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_main = self.window_id == MAIN_WINDOW_ID;
        let (role_badge, self_drawn_controls) = {
            let wm = self.coordinator.read(cx);
            let rec = wm.window_record(&self.window_id);
            (
                rec.map_or_else(|| "MAIN".to_owned(), |r| r.role.badge()),
                rec.is_none_or(|r| r.self_drawn_controls),
            )
        };

        let (conn_label, is_live, branch) = {
            let s = self.store.read(cx);
            let (lbl, live) = match s.connection_mode() {
                ConnectionMode::Connecting => ("UDS…".to_owned(), false),
                ConnectionMode::Live { cluster_id, .. } => (format!("LIVE · {cluster_id}"), true),
                ConnectionMode::Demo { .. } => ("SHOWCASE".to_owned(), false),
            };
            (lbl, live, s.git_branch().to_owned())
        };

        let is_dark = cx.theme().is_dark();
        let coord_for_close = self.coordinator.clone();
        let wid_for_close = self.window_id.clone();

        TitleBar::new()
            .window_controls(self_drawn_controls)
            .on_close_window(move |_, window, cx| {
                WindowCoordinator::request_close_window(
                    &coord_for_close,
                    &wid_for_close,
                    window,
                    cx,
                );
            })
            .child(
                h_flex()
                    .id(SharedString::from(format!("titlebar-{}", self.window_id)))
                    .test_support()
                    .w_full()
                    .pr_2()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .overflow_x_hidden()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child("SORAMUX"),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(cx.theme().radius)
                                    .bg(if is_main {
                                        cx.theme().secondary
                                    } else {
                                        cx.theme().primary
                                    })
                                    .text_xs()
                                    .text_color(if is_main {
                                        cx.theme().secondary_foreground
                                    } else {
                                        cx.theme().primary_foreground
                                    })
                                    .child(role_badge),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .border_color(if is_live {
                                        cx.theme().success
                                    } else {
                                        cx.theme().border
                                    })
                                    .text_xs()
                                    .text_color(if is_live {
                                        cx.theme().success
                                    } else {
                                        cx.theme().muted_foreground
                                    })
                                    .child(conn_label),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("⎇ {branch}")),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .map(|row| {
                                if is_main {
                                    row.child(self.render_main_controls(cx))
                                } else {
                                    row.child(self.render_popout_controls(cx))
                                }
                            })
                            .child(
                                Button::new("btn-theme-toggle")
                                    .xsmall()
                                    .ghost()
                                    .icon(if is_dark {
                                        IconName::Sun
                                    } else {
                                        IconName::Moon
                                    })
                                    .on_click(|_, window, cx| {
                                        let next = if cx.theme().is_dark() {
                                            ThemeMode::Light
                                        } else {
                                            ThemeMode::Dark
                                        };
                                        Theme::change(next, Some(window), cx);
                                    }),
                            ),
                    ),
            )
    }
}
