//! Left sidebar `SessionsPanel` listing active agent worktree sessions, status
//! badges, pending `AskHuman` count, and 1-click `+ New Session` creation.

use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window,
    component::{
        ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        dock::{Panel, PanelEvent, PanelId},
        h_flex,
        menu::PopupMenu,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};

use crate::{
    model::PanelKind,
    panels::PanelSlotMeta,
    store::{StoreEvent, WorkbenchStore},
};

pub struct SessionsPanel {
    meta: PanelSlotMeta,
    store: Entity<WorkbenchStore>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl SessionsPanel {
    pub fn new(
        panel_key: impl Into<String>,
        window_id: impl Into<String>,
        store: Entity<WorkbenchStore>,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let sub = cx.subscribe(&store, |_, _, ev: &StoreEvent, cx| {
            if matches!(
                ev,
                StoreEvent::SessionsChanged | StoreEvent::ActiveSessionChanged(_)
            ) {
                cx.notify();
            }
        });
        let obs = cx.observe(&store, |_, _, cx| cx.notify());

        Self {
            meta: PanelSlotMeta::new(panel_key, PanelKind::Sessions, window_id),
            store,
            focus_handle,
            _subscriptions: vec![sub, obs],
        }
    }

    pub fn meta(&self) -> &PanelSlotMeta {
        &self.meta
    }
}

impl EventEmitter<PanelEvent> for SessionsPanel {}

impl Focusable for SessionsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl gpui_kit::base::dock::Panel for SessionsPanel {
    fn panel_name(&self) -> &'static str {
        PanelKind::Sessions.panel_name()
    }

    fn closable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for SessionsPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(self.meta.tab_short_name(cx))
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.meta.render_tab_title(cx)
    }

    fn toolbar_buttons(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<Vec<Button>> {
        let pid = PanelId::from(cx.entity_id());
        self.meta.build_toolbar_buttons(pid, cx)
    }

    fn dropdown_menu(
        &mut self,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let pid = PanelId::from(cx.entity_id());
        self.meta.build_dropdown_menu(menu, pid, cx)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for SessionsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (sessions, active_sid, pending_asks) = {
            let s = self.store.read(cx);
            (
                s.sessions().to_vec(),
                s.active_session_id().to_owned(),
                s.pending_asks().to_vec(),
            )
        };

        v_flex()
            .id(SharedString::from(format!(
                "panel-sessions-{}",
                self.meta.panel_key()
            )))
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().sidebar)
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("WORKTREE SESSIONS ({})", sessions.len())),
                    )
                    .child(
                        Button::new("btn-new-session")
                            .xsmall()
                            .primary()
                            .icon(IconName::Plus)
                            .label("New")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.create_quick_session(cx));
                            })),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .p_2()
                    .gap_1p5()
                    .overflow_y_scrollbar()
                    .children(sessions.into_iter().map(|sess| {
                        let is_selected = sess.session_id == active_sid;
                        let has_ask = pending_asks.iter().any(|a| a.session_id == sess.session_id);
                        let sid = sess.session_id.clone();
                        let card_id = SharedString::from(format!("session-item-{sid}"));

                        v_flex()
                            .id(card_id)
                            .w_full()
                            .p_2()
                            .gap_1()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(if is_selected {
                                cx.theme().primary
                            } else if has_ask {
                                cx.theme().warning
                            } else {
                                cx.theme().border
                            })
                            .bg(if is_selected {
                                cx.theme().accent
                            } else {
                                cx.theme().background
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let target = sid.clone();
                                this.store.update(cx, |s, cx| s.select_session(target, cx));
                            }))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(sess.title),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded(cx.theme().radius)
                                            .bg(if has_ask {
                                                cx.theme().warning
                                            } else {
                                                cx.theme().muted
                                            })
                                            .text_xs()
                                            .text_color(if has_ask {
                                                cx.theme().warning_foreground
                                            } else {
                                                cx.theme().muted_foreground
                                            })
                                            .child(sess.status_label),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("{} · {}", sess.provider_id, sess.model_id))
                                    .child(format!("⎇ {}", sess.branch)),
                            )
                            .when(has_ask, |card| {
                                card.child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(cx.theme().warning)
                                        .child("⚠ Approval waiting"),
                                )
                            })
                    })),
            )
    }
}
