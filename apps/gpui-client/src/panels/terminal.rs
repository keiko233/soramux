//! Interactive GPU-rendered `TerminalPanel` backed by `vt100::Parser` (`src/pty.rs`)
//! and bridged to `soramuxd`'s `/ws/pty` stream (with an interactive offline ANSI
//! shell in Showcase Mode).

use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement as _, Render, ScrollDelta, ScrollEvent, SharedString, Styled as _, Subscription,
    Window,
    component::{
        ActiveTheme as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{Panel, PanelEvent, PanelId},
        h_flex,
        menu::PopupMenu,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rgb,
};

use crate::{
    demo::DEMO_TERMINAL_BANNER,
    model::PanelKind,
    panels::{PanelSlotMeta, PanelWindowBridge},
    pty::{TerminalEmulator, encode_keystroke_to_pty},
    store::{StoreEvent, WorkbenchStore},
};

pub struct TerminalPanel {
    meta: PanelSlotMeta,
    store: Entity<WorkbenchStore>,
    focus_handle: FocusHandle,
    emulator: TerminalEmulator,
    _subscriptions: Vec<Subscription>,
}

impl TerminalPanel {
    pub fn new(
        panel_key: impl Into<String>,
        window_id: impl Into<String>,
        store: Entity<WorkbenchStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let panel_key = panel_key.into();
        let window_id = window_id.into();
        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut emulator = TerminalEmulator::new(24, 110, 1000);
        if !store.read(cx).is_live() {
            emulator.feed_bytes(DEMO_TERMINAL_BANNER.as_bytes());
        }

        let sub_pty = cx.subscribe(&store, |this, _, ev: &StoreEvent, cx| {
            if let StoreEvent::PtyBytes(bytes) = ev {
                this.emulator.feed_bytes(bytes);
                cx.notify();
            }
        });
        let sub_focus = cx.on_focus(&focus_handle, window, |_, _, cx| cx.notify());
        let sub_blur = cx.on_blur(&focus_handle, window, |_, _, cx| cx.notify());

        Self {
            meta: PanelSlotMeta::new(panel_key, PanelKind::Terminal, window_id),
            store,
            focus_handle,
            emulator,
            _subscriptions: vec![sub_pty, sub_focus, sub_blur],
        }
    }

    pub fn meta(&self) -> &PanelSlotMeta {
        &self.meta
    }

    pub fn plain_contents(&self) -> String {
        self.emulator.plain_contents()
    }

    pub fn send_input_bytes(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if self.store.read(cx).send_live_pty_input(bytes.to_vec()) {
            return;
        }
        let branch = self.store.read(cx).git_branch().to_owned();
        let windows_summary = format_open_windows_summary(cx);
        self.emulator
            .handle_demo_input(self.meta.panel_key(), bytes, &windows_summary, &branch);
        cx.notify();
    }

    fn on_terminal_key_down(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        if ks.modifiers.platform {
            return;
        }
        if let Some(bytes) = encode_keystroke_to_pty(
            &ks.key,
            ks.key_char.as_deref(),
            ks.modifiers.control,
            ks.modifiers.alt,
            ks.modifiers.shift,
        ) {
            self.send_input_bytes(&bytes, cx);
            cx.stop_propagation();
        }
    }

    fn on_terminal_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let dy = match event.delta {
            ScrollDelta::Lines(pt) => pt.y,
            ScrollDelta::Pixels(pt) => f32::from(pt.y) / 18.0,
        };
        let cur = self.emulator.scrollback();
        let next = if dy > 0.0 {
            cur.saturating_add(dy.ceil() as usize).min(1000)
        } else if dy < 0.0 {
            cur.saturating_sub((-dy).ceil() as usize)
        } else {
            cur
        };
        self.emulator.set_scrollback(next);
        cx.notify();
    }
}

fn format_open_windows_summary(cx: &App) -> String {
    let snaps = PanelWindowBridge::all_windows(cx);
    if snaps.is_empty() {
        return "  - main [default]".to_owned();
    }
    snaps
        .into_iter()
        .map(|w| {
            format!(
                "  - {} ({}) -> [{}] (session={})",
                w.badge,
                w.window_id,
                w.panel_keys.join(", "),
                w.session_id
            )
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}

impl EventEmitter<PanelEvent> for TerminalPanel {}

impl Focusable for TerminalPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl gpui_kit::base::dock::Panel for TerminalPanel {
    fn panel_name(&self) -> &'static str {
        PanelKind::Terminal.panel_name()
    }
}

impl Panel for TerminalPanel {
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

impl Render for TerminalPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_focused = self.focus_handle.is_focused(window);
        let lines = self.emulator.render_styled_rows(true);
        let scrollback = self.emulator.scrollback();
        let (rows, cols) = self.emulator.size();
        let key_slug = self.meta.panel_key().replace(':', "-");
        let term_bg = rgb(0x11141a);
        let term_fg = rgb(0xd8dee9);

        v_flex()
            .id(SharedString::from(format!("panel-terminal-{key_slug}")))
            .size_full()
            .bg(term_bg)
            .text_color(term_fg)
            // Quick terminal toolbar (preset commands + Clear)
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "VT100 · `{}` · {cols}×{rows}{}",
                                self.meta.panel_key(),
                                if scrollback > 0 {
                                    format!(" · scrollback -{scrollback}")
                                } else {
                                    String::new()
                                }
                            )),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .children(
                                [
                                    ("status", "status\r"),
                                    ("windows", "windows\r"),
                                    ("colors", "colors\r"),
                                ]
                                .into_iter()
                                .map(|(lbl, seq)| {
                                    let btn_id =
                                        SharedString::from(format!("term-cmd-{lbl}-{key_slug}"));
                                    Button::new(btn_id).xsmall().ghost().label(lbl).on_click(
                                        cx.listener(move |this, _, window, cx| {
                                            this.focus_handle.focus(window, cx);
                                            this.send_input_bytes(seq.as_bytes(), cx);
                                        }),
                                    )
                                }),
                            )
                            .child(
                                Button::new(SharedString::from(format!("term-clear-{key_slug}")))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Close)
                                    .label("Clear")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.focus_handle.focus(window, cx);
                                        this.send_input_bytes(b"clear\r", cx);
                                    })),
                            ),
                    ),
            )
            // GPU-rendered VT100 cell-run viewport
            .child(
                v_flex()
                    .track_focus(&self.focus_handle)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| {
                            this.focus_handle.focus(window, cx);
                            cx.notify();
                        }),
                    )
                    .on_key_down(cx.listener(Self::on_terminal_key_down))
                    .on_scroll(cx.listener(Self::on_terminal_wheel))
                    .flex_1()
                    .min_h_0()
                    .p_2p5()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(12.5))
                    .line_height(px(18.0))
                    .overflow_hidden()
                    .children(lines.into_iter().map(|line| {
                        h_flex()
                            .h(px(18.0))
                            .w_full()
                            .items_center()
                            .whitespace_nowrap()
                            .children(line.into_iter().map(|span| {
                                let cursor_bg = if is_focused {
                                    cx.theme().primary
                                } else {
                                    cx.theme().muted_foreground
                                };
                                div()
                                    .when(span.bold, |d| d.font_weight(FontWeight::BOLD))
                                    .when(span.italic, |d| d.italic())
                                    .when(span.underline, |d| d.underline())
                                    .when_some(span.fg, |d, fg| d.text_color(fg))
                                    .when_some(span.bg, |d, bg| d.bg(bg))
                                    .when(span.is_cursor, |d| {
                                        d.bg(cursor_bg)
                                            .text_color(cx.theme().primary_foreground)
                                    })
                                    .child(span.text)
                            }))
                    })),
            )
    }
}
