//! `EditorPanel` powered by GPUI Kit 1.0's 200K-line Rope + Tree-sitter `Editor`
//! (`EditorState` with line numbers, indent guides, code folding, workspace file
//! tabs, soft-wrap toggle, and SHA-256 CAS `WriteFile` atomic save).

use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window,
    component::{
        ActiveTheme as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{Panel, PanelEvent, PanelId},
        h_flex,
        input::{Editor, EditorState, InputEvent, TabSize},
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

pub struct EditorPanel {
    meta: PanelSlotMeta,
    store: Entity<WorkbenchStore>,
    focus_handle: FocusHandle,
    editor_state: Entity<EditorState>,
    synced_revision: u64,
    soft_wrap: bool,
    suppress_change: bool,
    _subscriptions: Vec<Subscription>,
}

impl EditorPanel {
    pub fn new(
        panel_key: impl Into<String>,
        window_id: impl Into<String>,
        store: Entity<WorkbenchStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let initial_buf = store.read(cx).editor_buffer().clone();

        let editor_state = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(initial_buf.language.clone())
                .line_number(true)
                .indent_guides(true)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .soft_wrap(false)
                .default_value(initial_buf.content.clone())
                .placeholder("Select a worktree file to inspect or edit…")
        });

        let sub_editor = cx.subscribe(&editor_state, |this, editor, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) && !this.suppress_change {
                let text = editor.read(cx).value().to_string();
                this.store
                    .update(cx, |s, cx| s.mark_editor_text_edited(text, cx));
            }
        });

        let sub_store = cx.subscribe_in(
            &store,
            window,
            |this, store, ev: &StoreEvent, window, cx| {
                if matches!(ev, StoreEvent::EditorBufferLoaded) {
                    let buf = store.read(cx).editor_buffer().clone();
                    if buf.revision != this.synced_revision {
                        this.synced_revision = buf.revision;
                        this.suppress_change = true;
                        this.editor_state.update(cx, |ed, cx| {
                            ed.set_highlighter(buf.language, cx);
                            ed.set_value(buf.content, window, cx);
                        });
                        this.suppress_change = false;
                        cx.notify();
                    }
                }
            },
        );
        let obs_store = cx.observe(&store, |_, _, cx| cx.notify());

        Self {
            meta: PanelSlotMeta::new(panel_key, PanelKind::Editor, window_id),
            store,
            focus_handle,
            editor_state,
            synced_revision: initial_buf.revision,
            soft_wrap: false,
            suppress_change: false,
            _subscriptions: vec![sub_editor, sub_store, obs_store],
        }
    }

    pub fn meta(&self) -> &PanelSlotMeta {
        &self.meta
    }

    pub fn editor_state(&self) -> &Entity<EditorState> {
        &self.editor_state
    }
}

impl EventEmitter<PanelEvent> for EditorPanel {}

impl Focusable for EditorPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl gpui_kit::base::dock::Panel for EditorPanel {
    fn panel_name(&self) -> &'static str {
        PanelKind::Editor.panel_name()
    }
}

impl Panel for EditorPanel {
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

impl Render for EditorPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (workspace_files, buf) = {
            let s = self.store.read(cx);
            (s.workspace_files().to_vec(), s.editor_buffer().clone())
        };
        let key_slug = self.meta.panel_key().replace(':', "-");

        v_flex()
            .id(SharedString::from(format!("panel-editor-{key_slug}")))
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            // Workspace file switcher + CAS SHA-256 Save header
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .gap_1p5()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .overflow_x_scrollbar()
                            .children(workspace_files.into_iter().enumerate().map(|(ix, path)| {
                                let is_cur = path == buf.relative_path;
                                let short = path.rsplit('/').next().unwrap_or(&path).to_owned();
                                let target = path.clone();
                                let btn_id =
                                    SharedString::from(format!("editor-tab-{ix}-{key_slug}"));
                                Button::new(btn_id)
                                    .xsmall()
                                    .map(|b| if is_cur { b.primary() } else { b.ghost() })
                                    .label(if is_cur && buf.dirty {
                                        format!("{short} ●")
                                    } else {
                                        short
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let p = target.clone();
                                        this.store
                                            .update(cx, |s, cx| s.open_workspace_file(p, cx));
                                    }))
                            })),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("{} · {}", buf.language, buf.status_note)),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "btn-editor-wrap-{key_slug}"
                                )))
                                .xsmall()
                                .map(|b| if self.soft_wrap { b.outline() } else { b.ghost() })
                                .label("Wrap")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.soft_wrap = !this.soft_wrap;
                                    let wrap = this.soft_wrap;
                                    this.editor_state.update(cx, |ed, cx| {
                                        ed.set_soft_wrap(wrap, window, cx);
                                    });
                                    cx.notify();
                                })),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "btn-editor-save-{key_slug}"
                                )))
                                .xsmall()
                                .map(|b| if buf.dirty { b.primary() } else { b.outline() })
                                .icon(IconName::Check)
                                .label("Save CAS")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let text = this.editor_state.read(cx).value().to_string();
                                    this.store
                                        .update(cx, |s, cx| s.save_editor_buffer(text, cx));
                                })),
                            ),
                    ),
            )
            .child(
                div().flex_1().min_h_0().child(
                    Editor::new(&self.editor_state).bordered(false),
                ),
            )
    }
}
