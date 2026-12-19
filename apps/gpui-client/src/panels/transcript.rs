//! Center `TranscriptPanel` powered by GPUI Kit 1.0 `TextViewState` (`push_str`
//! incremental streaming + `stream_fade`), `ShimmerText`, expandable Reasoning &
//! stdout-preserving `ToolCallGroup` cards, `AskHuman` approval banner, and a
//! window-session-aware multi-mode prompt composer (`Send`, `Queue`, `Steer`, `Stop`).

use std::collections::BTreeMap;

use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    component::{
        ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        dock::{Panel, PanelEvent, PanelId},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::PopupMenu,
        scroll::ScrollableElement as _,
        shimmer::ShimmerText,
        text::{TextView, TextViewState},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};
use soramux_proto::v1::PromptDispatchMode;

use crate::{
    model::{PanelKind, TimelineRow, TimelineRowKind},
    panels::{PanelSlotMeta, PanelWindowBridge},
    store::{StoreEvent, WorkbenchStore},
};

pub struct TranscriptPanel {
    meta: PanelSlotMeta,
    store: Entity<WorkbenchStore>,
    focus_handle: FocusHandle,
    composer_input: Entity<InputState>,
    scroll_handle: ScrollHandle,
    /// Retained `TextViewState` per `(session_id, row.id)`, tracking `(entity, synced_bytes)`
    /// so 120Hz `StreamChunk` deltas call `state.push_str(&chunk, cx)` incrementally!
    assistant_views: BTreeMap<(String, u64), (Entity<TextViewState>, usize)>,
    _subscriptions: Vec<Subscription>,
}

impl TranscriptPanel {
    pub fn new(
        panel_key: impl Into<String>,
        window_id: impl Into<String>,
        store: Entity<WorkbenchStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let panel_key = panel_key.into();
        let window_id = window_id.into();
        let focus_handle = cx.focus_handle();
        let composer_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Prompt agent, /goal, or @file…"));

        let sub_input = cx.subscribe_in(
            &composer_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = ev {
                    this.dispatch_composer(
                        PromptDispatchMode::PROMPT_DISPATCH_MODE_UNSPECIFIED,
                        window,
                        cx,
                    );
                }
            },
        );

        let sub_store = cx.subscribe(&store, |this, store, ev: &StoreEvent, cx| match ev {
            StoreEvent::StreamChunk { row_id, chunk } => {
                let active_sid = store.read(cx).active_session_id().to_owned();
                if let Some((view_state, synced_len)) =
                    this.assistant_views.get_mut(&(active_sid, *row_id))
                {
                    *synced_len += chunk.len();
                    view_state.update(cx, |st, cx| st.push_str(chunk, cx));
                } else {
                    this.sync_assistant_markdown_states(cx);
                }
                this.scroll_handle.scroll_to_bottom();
                cx.notify();
            }
            StoreEvent::TranscriptChanged | StoreEvent::ActiveSessionChanged(_) => {
                this.sync_assistant_markdown_states(cx);
                this.scroll_handle.scroll_to_bottom();
                cx.notify();
            }
            _ => {}
        });
        let obs_store = cx.observe(&store, |_, _, cx| cx.notify());

        let mut this = Self {
            meta: PanelSlotMeta::new(panel_key, PanelKind::Transcript, window_id),
            store,
            focus_handle,
            composer_input,
            scroll_handle: ScrollHandle::new(),
            assistant_views: BTreeMap::new(),
            _subscriptions: vec![sub_input, sub_store, obs_store],
        };
        this.sync_assistant_markdown_states(cx);
        this
    }

    pub fn meta(&self) -> &PanelSlotMeta {
        &self.meta
    }

    pub fn composer_input(&self) -> &Entity<InputState> {
        &self.composer_input
    }

    fn effective_session_id(&self, cx: &App) -> String {
        PanelWindowBridge::window_session_id(&self.meta.window_id(), cx)
    }

    fn sync_assistant_markdown_states(&mut self, cx: &mut Context<Self>) {
        let sid = self.effective_session_id(cx);
        let rows = self.store.read(cx).timeline_rows_for_session(&sid);
        self.sync_rows_into_views(&sid, &rows, cx);
    }

    fn sync_rows_into_views(&mut self, sid: &str, rows: &[TimelineRow], cx: &mut Context<Self>) {
        for row in rows {
            if let TimelineRowKind::Assistant { markdown, .. } = &row.kind {
                let key = (sid.to_owned(), row.id);
                if let Some((view_entity, synced_bytes)) = self.assistant_views.get_mut(&key) {
                    if markdown.len() > *synced_bytes {
                        let delta = &markdown[*synced_bytes..];
                        *synced_bytes = markdown.len();
                        view_entity.update(cx, |st, cx| st.push_str(delta, cx));
                    } else if markdown.len() != *synced_bytes {
                        *synced_bytes = markdown.len();
                        let full = markdown.clone();
                        view_entity.update(cx, |st, cx| st.set_text(&full, cx));
                    }
                } else {
                    let initial = markdown.clone();
                    let len = initial.len();
                    let view_entity =
                        cx.new(|cx| TextViewState::markdown(&initial, cx).selectable(true));
                    self.assistant_views.insert(key, (view_entity, len));
                }
            }
        }
    }

    fn dispatch_composer(
        &mut self,
        mode: PromptDispatchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.composer_input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        let target_sid = self.effective_session_id(cx);
        self.composer_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.store.update(cx, |s, cx| {
            s.submit_prompt_for_session(target_sid, text, mode, cx);
        });
        self.sync_assistant_markdown_states(cx);
        self.scroll_handle.scroll_to_bottom();
    }
}

impl EventEmitter<PanelEvent> for TranscriptPanel {}

impl Focusable for TranscriptPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl gpui_kit::base::dock::Panel for TranscriptPanel {
    fn panel_name(&self) -> &'static str {
        PanelKind::Transcript.panel_name()
    }
}

impl Panel for TranscriptPanel {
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

impl Render for TranscriptPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wid = self.meta.window_id();
        let target_sid = self.effective_session_id(cx);
        let is_pinned = PanelWindowBridge::is_pinned_secondary(&wid, cx);

        let (rows, session_asks, is_streaming, sess_info) = {
            let s = self.store.read(cx);
            let rows = s.timeline_rows_for_session(&target_sid);
            let asks: Vec<_> = s
                .pending_asks()
                .iter()
                .filter(|a| a.session_id == target_sid)
                .cloned()
                .collect();
            (
                rows,
                asks,
                s.is_demo_streaming(),
                s.session_by_id(&target_sid).cloned(),
            )
        };

        self.sync_rows_into_views(&target_sid, &rows, cx);
        let key_slug = self.meta.panel_key().replace(':', "-");

        v_flex()
            .id(SharedString::from(format!("panel-transcript-{key_slug}")))
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            // Session header bar
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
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
                                    .child(
                                        sess_info
                                            .as_ref()
                                            .map_or_else(|| target_sid.clone(), |s| s.title.clone()),
                                    ),
                            )
                            .when(is_pinned, |row| {
                                row.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded(cx.theme().radius)
                                        .bg(cx.theme().primary)
                                        .text_xs()
                                        .text_color(cx.theme().primary_foreground)
                                        .child(format!("📌 Pinned · {target_sid}")),
                                )
                            }),
                    )
                    .when(is_streaming, |row| {
                        row.child(
                            div()
                                .text_xs()
                                .child(ShimmerText::new("Streaming 120Hz ACP deltas…")),
                        )
                    }),
            )
            // Pending AskHuman approval cards
            .children(session_asks.into_iter().map(|ask| {
                let ask_id_allow = ask.ask_id.clone();
                let ask_id_reject = ask.ask_id.clone();
                let allow_btn = SharedString::from(format!("ask-allow-{}", ask.ask_id));
                let reject_btn = SharedString::from(format!("ask-reject-{}", ask.ask_id));

                v_flex()
                    .id(SharedString::from(format!("ask-card-{}", ask.ask_id)))
                    .mx_3()
                    .mt_2()
                    .p_2p5()
                    .gap_1p5()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().warning)
                    .bg(cx.theme().muted)
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().warning)
                                    .child(format!("⚠ {}", ask.title)),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Button::new(allow_btn)
                                            .xsmall()
                                            .primary()
                                            .icon(IconName::Check)
                                            .label("Allow Once")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let id = ask_id_allow.clone();
                                                this.store.update(cx, |s, cx| {
                                                    s.resolve_pending_ask(id, true, cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new(reject_btn)
                                            .xsmall()
                                            .outline()
                                            .icon(IconName::Close)
                                            .label("Reject")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let id = ask_id_reject.clone();
                                                this.store.update(cx, |s, cx| {
                                                    s.resolve_pending_ask(id, false, cx);
                                                });
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().foreground)
                            .child(ask.summary),
                    )
            }))
            // Scrollable transcript timeline
            .child(
                v_flex()
                    .id(SharedString::from(format!("transcript-scroll-{key_slug}")))
                    .track_scroll(&self.scroll_handle)
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .gap_2p5()
                    .overflow_y_scrollbar()
                    .children(rows.into_iter().map(|row| {
                        self.render_timeline_row(&target_sid, row, cx)
                    })),
            )
            // Multi-mode Prompt Composer (`Send`, `Queue`, `Steer`, `Stop`)
            .child(
                h_flex()
                    .w_full()
                    .p_2p5()
                    .gap_1p5()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.composer_input).small()))
                    .child(
                        Button::new(SharedString::from(format!("btn-send-{key_slug}")))
                            .small()
                            .primary()
                            .label("Send")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dispatch_composer(
                                    PromptDispatchMode::PROMPT_DISPATCH_MODE_UNSPECIFIED,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("btn-queue-{key_slug}")))
                            .small()
                            .outline()
                            .label("Queue")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dispatch_composer(
                                    PromptDispatchMode::PROMPT_DISPATCH_MODE_QUEUE,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("btn-steer-{key_slug}")))
                            .small()
                            .ghost()
                            .label("Steer")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dispatch_composer(
                                    PromptDispatchMode::PROMPT_DISPATCH_MODE_STEER,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("btn-stop-{key_slug}")))
                            .small()
                            .ghost()
                            .icon(IconName::Pause)
                            .label("Stop")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let sid = this.effective_session_id(cx);
                                this.store
                                    .update(cx, |s, cx| s.cancel_turn_for_session(sid, cx));
                            })),
                    ),
            )
    }
}

impl TranscriptPanel {
    fn render_timeline_row(
        &self,
        sid: &str,
        row: TimelineRow,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        match row.kind {
            TimelineRowKind::User { text } => v_flex()
                .w_full()
                .p_2p5()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().primary)
                .bg(cx.theme().accent)
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(cx.theme().primary)
                        .child("OPERATOR"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .child(text),
                )
                .into_any_element(),

            TimelineRowKind::Reasoning {
                toggle_key,
                preview,
                full_text,
                expanded,
            } => {
                let tk = toggle_key.clone();
                v_flex()
                    .id(SharedString::from(toggle_key))
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store
                            .update(cx, |s, cx| s.toggle_row_expanded(&tk, cx));
                    }))
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "{} Thought · {}",
                                if expanded { "▾" } else { "▸" },
                                preview
                            )),
                    )
                    .when(expanded, |el| {
                        el.child(
                            div()
                                .mt_1p5()
                                .text_xs()
                                .text_color(cx.theme().foreground)
                                .child(full_text),
                        )
                    })
                    .into_any_element()
            }

            TimelineRowKind::ToolGroup {
                toggle_key,
                title,
                status,
                output_log,
                expanded,
            } => {
                let tk = toggle_key.clone();
                v_flex()
                    .id(SharedString::from(toggle_key))
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store
                            .update(cx, |s, cx| s.toggle_row_expanded(&tk, cx));
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(format!(
                                        "{} Tool · `{title}`",
                                        if expanded { "▾" } else { "▸" }
                                    )),
                            )
                            .child(div().text_color(cx.theme().muted_foreground).child(status)),
                    )
                    .when(expanded && !output_log.is_empty(), |el| {
                        el.child(
                            div()
                                .mt_1p5()
                                .p_2()
                                .rounded(cx.theme().radius)
                                .bg(cx.theme().background)
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(output_log),
                        )
                    })
                    .into_any_element()
            }

            TimelineRowKind::Assistant { streaming, .. } => {
                let key = (sid.to_owned(), row.id);
                let Some((state_entity, _)) = self.assistant_views.get(&key) else {
                    return div().into_any_element();
                };
                let row_id = row.id;

                v_flex()
                    .w_full()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .gap_1p5()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("AGENT"),
                            )
                            .when(streaming, |hdr| {
                                hdr.child(div().text_xs().child(ShimmerText::new("Generating…")))
                            }),
                    )
                    .child(
                        TextView::new(state_entity)
                            .stream_fade(true)
                            .selectable(true)
                            .scrollable(false)
                            .code_block_actions(move |block, _, _| {
                                let code_text = block.code().to_string();
                                Button::new(SharedString::from(format!(
                                    "copy-code-{row_id}-{}",
                                    code_text.len()
                                )))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Copy)
                                .label("Copy")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        code_text.clone(),
                                    ));
                                })
                            }),
                    )
                    .into_any_element()
            }

            TimelineRowKind::Plan { steps } => v_flex()
                .w_full()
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
                        .child("AGENT PLAN"),
                )
                .children(steps.into_iter().map(|(step, st)| {
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("• [{st}] {step}"))
                }))
                .into_any_element(),
        }
    }
}
