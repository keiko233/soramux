//! `ChangesPanel` powered by GPUI Kit 1.0's virtualized `Diff` & `DiffState`
//! (Split / Unified modes, Word intraline diff, sticky file headers with
//! Stage / Unstage / Edit buttons, line-range inline review `DiffAnnotation`s,
//! deterministic per-hunk Stage / Discard, and native `GitCommit`).

use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window,
    component::{
        ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        diff::{
            Diff, DiffAnnotation, DiffEvent, DiffFile, DiffHoverHighlight, DiffInlineUnit,
            DiffLinePosition, DiffLineRange, DiffMode, DiffParseOptions, DiffState,
        },
        dock::{Panel, PanelEvent, PanelId},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::PopupMenu,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};

use crate::{
    model::{PanelKind, filter_patch_for_file, summarize_patch_hunks},
    panels::PanelSlotMeta,
    store::{StoreEvent, WorkbenchStore},
};

pub struct ChangesPanel {
    meta: PanelSlotMeta,
    store: Entity<WorkbenchStore>,
    focus_handle: FocusHandle,
    diff_state: Entity<DiffState>,
    selected_range: Option<DiffLineRange>,
    comment_input: Entity<InputState>,
    commit_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl ChangesPanel {
    pub fn new(
        panel_key: impl Into<String>,
        window_id: impl Into<String>,
        store: Entity<WorkbenchStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let diff_state = cx.new(|cx| {
            let mut st = DiffState::new([], cx).with_mode(DiffMode::Split);
            st.set_inline_unit(Some(DiffInlineUnit::Word), cx);
            st
        });

        let comment_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Add inline review note for selected lines…")
        });
        let commit_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Commit message (leave empty to auto-generate)…")
        });

        let sub_diff = cx.subscribe(&diff_state, |this, _, ev: &DiffEvent, cx| {
            if let DiffEvent::SelectionChanged(range) = ev {
                this.selected_range = range.clone();
                cx.notify();
            }
        });

        let sub_commit_enter = cx.subscribe_in(
            &commit_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = ev {
                    this.submit_commit(window, cx);
                }
            },
        );

        let sub_store = cx.subscribe(&store, |this, _, ev: &StoreEvent, cx| {
            if matches!(
                ev,
                StoreEvent::GitChanged | StoreEvent::ActiveSessionChanged(_)
            ) {
                this.reload_diff_files(cx);
                cx.notify();
            }
        });
        let obs_store = cx.observe(&store, |_, _, cx| cx.notify());

        let mut this = Self {
            meta: PanelSlotMeta::new(panel_key, PanelKind::Changes, window_id),
            store,
            focus_handle,
            diff_state,
            selected_range: None,
            comment_input,
            commit_input,
            _subscriptions: vec![sub_diff, sub_commit_enter, sub_store, obs_store],
        };
        this.reload_diff_files(cx);
        this
    }

    pub fn meta(&self) -> &PanelSlotMeta {
        &self.meta
    }

    pub fn commit_input(&self) -> &Entity<InputState> {
        &self.commit_input
    }

    fn reload_diff_files(&mut self, cx: &mut Context<Self>) {
        let (raw_patch, prefs) = {
            let s = self.store.read(cx);
            (s.git_patch().to_owned(), s.diff_prefs().clone())
        };
        let effective_patch = match &prefs.filter_path {
            Some(target) => filter_patch_for_file(&raw_patch, target),
            None => raw_patch,
        };
        let opts = DiffParseOptions::new().truncated_hunks(true);
        let files = DiffFile::parse_with(&effective_patch, opts)
            .or_else(|_| DiffFile::parse(&effective_patch))
            .unwrap_or_default();

        self.diff_state.update(cx, |st, cx| {
            st.set_mode(prefs.mode, cx);
            st.set_inline_unit(prefs.word_diff.then_some(DiffInlineUnit::Word), cx);
            st.set_files(files, cx);
        });
    }

    fn submit_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let msg = self.commit_input.read(cx).value().to_string();
        self.commit_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.store.update(cx, |s, cx| s.commit_changes(msg, cx));
    }

    fn submit_review_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = &self.selected_range else {
            return;
        };
        let body = self.comment_input.read(cx).value().to_string();
        if body.trim().is_empty() {
            return;
        }
        let path = range.path().clone();
        let side = range.side();
        let line = range.end();
        self.comment_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.store.update(cx, |s, cx| {
            s.add_inline_review_comment(path, side, line, body, cx);
        });
    }
}

impl EventEmitter<PanelEvent> for ChangesPanel {}

impl Focusable for ChangesPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl gpui_kit::base::dock::Panel for ChangesPanel {
    fn panel_name(&self) -> &'static str {
        PanelKind::Changes.panel_name()
    }
}

impl Panel for ChangesPanel {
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

impl Render for ChangesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (files, prefs, comments, patch) = {
            let s = self.store.read(cx);
            (
                s.git_files().to_vec(),
                s.diff_prefs().clone(),
                s.review_comments().to_vec(),
                s.git_patch().to_owned(),
            )
        };

        let hunks = summarize_patch_hunks(&patch);
        let annotations: Vec<DiffAnnotation> = comments
            .iter()
            .map(|c| {
                DiffAnnotation::line(
                    c.id.clone(),
                    DiffLinePosition::new(c.path.clone(), c.side, c.line),
                )
            })
            .collect();

        let comments_for_render = comments.clone();
        let store_for_header = self.store.clone();
        let files_for_header = files.clone();
        let key_slug = self.meta.panel_key().replace(':', "-");

        v_flex()
            .id(SharedString::from(format!("panel-changes-{key_slug}")))
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            // Mode & Filter Toolbar (Split / Unified / Word / Wrap + File filter chips)
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new(SharedString::from(format!("diff-split-{key_slug}")))
                                    .xsmall()
                                    .map(|b| {
                                        if prefs.mode == DiffMode::Split {
                                            b.primary()
                                        } else {
                                            b.ghost()
                                        }
                                    })
                                    .label("Split")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store.update(cx, |s, cx| {
                                            s.set_diff_mode(DiffMode::Split, cx);
                                        });
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "diff-unified-{key_slug}"
                                )))
                                .xsmall()
                                .map(|b| {
                                    if prefs.mode == DiffMode::Unified {
                                        b.primary()
                                    } else {
                                        b.ghost()
                                    }
                                })
                                .label("Unified")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.store.update(cx, |s, cx| {
                                        s.set_diff_mode(DiffMode::Unified, cx);
                                    });
                                })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("diff-word-{key_slug}")))
                                    .xsmall()
                                    .map(|b| if prefs.word_diff { b.outline() } else { b.ghost() })
                                    .label("Word")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store.update(cx, |s, cx| {
                                            s.toggle_diff_word_unit(cx);
                                        });
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("diff-wrap-{key_slug}")))
                                    .xsmall()
                                    .map(|b| if prefs.soft_wrap { b.outline() } else { b.ghost() })
                                    .label("Wrap")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store
                                            .update(cx, |s, cx| s.toggle_diff_soft_wrap(cx));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .overflow_x_scrollbar()
                            .child(
                                Button::new(SharedString::from(format!("diff-all-{key_slug}")))
                                    .xsmall()
                                    .map(|b| {
                                        if prefs.filter_path.is_none() {
                                            b.primary()
                                        } else {
                                            b.ghost()
                                        }
                                    })
                                    .label(format!("All ({})", files.len()))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store
                                            .update(cx, |s, cx| s.set_diff_filter_path(None, cx));
                                    })),
                            )
                            .children(files.iter().enumerate().map(|(ix, f)| {
                                let is_cur = prefs.filter_path.as_deref() == Some(f.path.as_str());
                                let short = f.path.rsplit('/').next().unwrap_or(&f.path).to_owned();
                                let target_path = f.path.clone();
                                Button::new(SharedString::from(format!(
                                    "diff-file-{ix}-{key_slug}"
                                )))
                                .xsmall()
                                .map(|b| if is_cur { b.primary() } else { b.ghost() })
                                .label(format!(
                                    "{} {short}",
                                    if f.staged { "✓" } else { "•" }
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let p = target_path.clone();
                                    this.store
                                        .update(cx, |s, cx| s.set_diff_filter_path(Some(p), cx));
                                }))
                            })),
                    ),
            )
            // Deterministic per-hunk Stage / Discard bar
            .when(!hunks.is_empty(), |col| {
                col.child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1()
                        .gap_1()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .items_center()
                        .overflow_x_scrollbar()
                        .children(hunks.into_iter().take(4).enumerate().map(
                            |(flat_ix, (path, hunk_ix, _))| {
                                let short = path.rsplit('/').next().unwrap_or(&path).to_owned();
                                let stage_path = path.clone();
                                h_flex()
                                    .items_center()
                                    .gap_0p5()
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "stage-hunk-{flat_ix}-{key_slug}"
                                        )))
                                        .xsmall()
                                        .outline()
                                        .label(format!("+Stage {short}#{}", hunk_ix + 1))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let p = stage_path.clone();
                                            this.store.update(cx, |s, cx| {
                                                s.stage_or_discard_hunk(p, hunk_ix, false, cx);
                                            });
                                        })),
                                    )
                            },
                        )),
                )
            })
            // Selected gutter line-range inline review comment composer
            .when_some(self.selected_range.clone(), |col, range| {
                col.child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1p5()
                        .gap_1p5()
                        .border_b_1()
                        .border_color(cx.theme().primary)
                        .bg(cx.theme().accent)
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(cx.theme().primary)
                                .child(format!(
                                    "{}:L{}–{}",
                                    range.path(),
                                    range.start(),
                                    range.end()
                                )),
                        )
                        .child(div().flex_1().child(Input::new(&self.comment_input).xsmall()))
                        .child(
                            Button::new(SharedString::from(format!(
                                "btn-add-review-note-{key_slug}"
                            )))
                            .xsmall()
                            .primary()
                            .label("Add Note")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_review_comment(window, cx);
                            })),
                        ),
                )
            })
            // Main virtualized GPUI Kit 1.0 Diff surface
            .child(
                div().flex_1().min_h_0().child(
                    Diff::new(&self.diff_state)
                        .line_number(true)
                        .syntax_highlight(true)
                        .sticky_header(true)
                        .hover_highlight(DiffHoverHighlight::Both)
                        .soft_wrap(prefs.soft_wrap)
                        .annotations(annotations)
                        .render_annotation(move |ann, _, cx| {
                            let body = comments_for_render
                                .iter()
                                .find(|c| &ElementId::from(c.id.clone()) == ann.id())
                                .map(|c| c.body.clone())
                                .unwrap_or_default();
                            h_flex()
                                .mx_3()
                                .my_1()
                                .px_3()
                                .py_1p5()
                                .gap_2()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(cx.theme().primary)
                                .bg(cx.theme().muted)
                                .text_xs()
                                .text_color(cx.theme().foreground)
                                .child(format!("💬 Review Note · {body}"))
                        })
                        .render_header_suffix(move |diff_file, _, _| {
                            let path_str = diff_file.path().to_string();
                            let is_staged = files_for_header
                                .iter()
                                .find(|f| f.path == path_str)
                                .is_some_and(|f| f.staged);
                            let store_stage = store_for_header.clone();
                            let store_edit = store_for_header.clone();
                            let path_stage = path_str.clone();
                            let path_edit = path_str.clone();

                            h_flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "hdr-stage-{path_str}"
                                    )))
                                    .xsmall()
                                    .outline()
                                    .label(if is_staged { "Unstage" } else { "Stage" })
                                    .on_click(move |_, _, cx| {
                                        let p = path_stage.clone();
                                        store_stage
                                            .update(cx, |s, cx| s.stage_file(p, !is_staged, cx));
                                    }),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "hdr-edit-{path_str}"
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::FileText)
                                    .label("Edit")
                                    .on_click(move |_, _, cx| {
                                        let p = path_edit.clone();
                                        store_edit
                                            .update(cx, |s, cx| s.open_workspace_file(p, cx));
                                    }),
                                )
                        }),
                ),
            )
            // Bottom Git Commit & Review Note Batch Dispatch Bar
            .child(
                h_flex()
                    .w_full()
                    .p_2()
                    .gap_1p5()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .items_center()
                    .when(!comments.is_empty(), |bar| {
                        bar.child(
                            Button::new(SharedString::from(format!(
                                "btn-send-review-batch-{key_slug}"
                            )))
                            .xsmall()
                            .outline()
                            .label(format!("Send {} Note(s) to Agent", comments.len()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| {
                                    s.dispatch_review_comments_to_agent(cx);
                                });
                            })),
                        )
                    })
                    .child(div().flex_1().child(Input::new(&self.commit_input).xsmall()))
                    .child(
                        Button::new(SharedString::from(format!("btn-git-commit-{key_slug}")))
                            .xsmall()
                            .primary()
                            .icon(IconName::Check)
                            .label("Commit")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_commit(window, cx);
                            })),
                    ),
            )
    }
}
