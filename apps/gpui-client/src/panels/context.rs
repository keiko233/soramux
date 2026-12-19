//! `ContextPanel`: live zero-port UDS transport inspector, active worktree
//! session telemetry, and multi-window topology view.

use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Window,
    component::{
        ActiveTheme as _, StyledExt as _,
        button::Button,
        dock::{Panel, PanelEvent, PanelId},
        h_flex,
        menu::PopupMenu,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
};

use crate::{
    model::{ConnectionMode, PanelKind},
    panels::{PanelSlotMeta, PanelWindowBridge},
    store::WorkbenchStore,
};

pub struct ContextPanel {
    meta: PanelSlotMeta,
    store: Entity<WorkbenchStore>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl ContextPanel {
    pub fn new(
        panel_key: impl Into<String>,
        window_id: impl Into<String>,
        store: Entity<WorkbenchStore>,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let obs = cx.observe(&store, |_, _, cx| cx.notify());
        Self {
            meta: PanelSlotMeta::new(panel_key, PanelKind::Context, window_id),
            store,
            focus_handle,
            _subscriptions: vec![obs],
        }
    }

    pub fn meta(&self) -> &PanelSlotMeta {
        &self.meta
    }
}

impl EventEmitter<PanelEvent> for ContextPanel {}

impl Focusable for ContextPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl gpui_kit::base::dock::Panel for ContextPanel {
    fn panel_name(&self) -> &'static str {
        PanelKind::Context.panel_name()
    }
}

impl Panel for ContextPanel {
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

impl Render for ContextPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wid = self.meta.window_id();
        let effective_sid = PanelWindowBridge::window_session_id(&wid, cx);
        let windows = PanelWindowBridge::all_windows(cx);

        let (conn_summary, sess_summary, changed_count, open_file) = {
            let s = self.store.read(cx);
            let conn = match s.connection_mode() {
                ConnectionMode::Connecting => "Connecting to local UDS / Named Pipe…".to_owned(),
                ConnectionMode::Live {
                    cluster_id,
                    version,
                    endpoint,
                } => format!("Live UDS · cluster={cluster_id} · v{version} · {endpoint}"),
                ConnectionMode::Demo { reason } => format!("Showcase Mode · {reason}"),
            };
            let sess = s.session_by_id(&effective_sid).cloned();
            (
                conn,
                sess,
                s.git_files().len(),
                s.editor_buffer().relative_path.clone(),
            )
        };

        v_flex()
            .id(SharedString::from(format!(
                "panel-context-{}",
                self.meta.panel_key()
            )))
            .track_focus(&self.focus_handle)
            .size_full()
            .p_3()
            .gap_3()
            .overflow_y_scrollbar()
            .bg(cx.theme().background)
            .child(
                v_flex()
                    .p_2p5()
                    .gap_1()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child("ZERO-PORT IPC & RENDERING ENGINE"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(conn_summary),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Renderer: GPUI Kit 1.0 (wgpu / Vulkan / Metal / DirectX 12, zero GTK4)"),
                    ),
            )
            .child(
                v_flex()
                    .p_2p5()
                    .gap_1()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(format!("WINDOW SESSION BINDING (`{wid}`)")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(if let Some(sess) = sess_summary {
                                format!(
                                    "{} · {} ({}) · branch `{}` · dir `{}`",
                                    sess.session_id,
                                    sess.provider_id,
                                    sess.model_id,
                                    sess.branch,
                                    sess.working_dir
                                )
                            } else {
                                format!("Session `{effective_sid}`")
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "Changed files: {changed_count} · Active Editor buffer: `{open_file}`"
                            )),
                    ),
            )
            .child(
                v_flex()
                    .p_2p5()
                    .gap_1p5()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(format!("MULTI-WINDOW DOCK TOPOLOGY ({})", windows.len())),
                    )
                    .children(windows.into_iter().map(|w| {
                        h_flex()
                            .w_full()
                            .justify_between()
                            .text_xs()
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(format!("{} (`{}`)", w.badge, w.window_id)),
                            )
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!(
                                        "[{}] · {}",
                                        w.panel_keys.join(", "),
                                        if w.follow_active_session {
                                            "Follow Main"
                                        } else {
                                            "Pinned"
                                        }
                                    )),
                            )
                    })),
            )
    }
}
