//! Headless `gpui-kit` 1.0 multi-window UI & workbench flow integration tests.

use gpui_kit::{
    AppContext, TestAppContext,
    component::diff::{DiffMode, DiffSide},
    point, px,
    test::TestWindowExt,
};
use soramux_gpui_client::{
    boot_workbench,
    model::{MAIN_WINDOW_ID, MainClosePolicy, PanelKind, WorkspacePreset},
    store::WorkbenchStore,
    wm::{WindowCoordinator, collect_dock_panel_ids},
};

#[gpui_kit::test]
async fn workbench_renders_self_drawn_titlebar_approves_ask_and_drives_diff_editor_terminal(
    cx: &mut TestAppContext,
) {
    let boot_task = cx.update(|cx| boot_workbench(true, cx));
    let (main_handle, _view) = boot_task.await.expect("boot_workbench should succeed");
    cx.run_until_parked();

    let store = cx.read(WorkbenchStore::global);
    let coord = cx.read(WindowCoordinator::global);

    // 1. Render initial frame, verify self-drawn TitleBar and click AskHuman Allow button.
    cx.update_window(main_handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("titlebar-main").is_some(),
            "self-drawn titlebar-main must render on frame 1"
        );
        assert_eq!(store.read(cx).pending_asks().len(), 1);
        window.click("ask-allow-ask-podman-test-01", cx);
        window.render_frame(cx);
    })
    .expect("main window update");

    cx.read(|cx| {
        assert!(
            store.read(cx).pending_asks().is_empty(),
            "clicking Allow must resolve pending AskHuman prompt"
        );
    });

    // 2. Exercise Split -> Unified Diff mode, inline review annotation, per-hunk stage, and commit.
    let initial_files_count = cx.read(|cx| store.read(cx).git_files().len());
    assert!(initial_files_count >= 2);

    cx.update(|cx| {
        store.update(cx, |s, cx| {
            s.set_diff_mode(DiffMode::Unified, cx);
            s.add_inline_review_comment(
                "crates/soramux-daemon/src/actors/session.rs".into(),
                DiffSide::Modified,
                44,
                "Ensure symlink targets outside worktree_root fail closed.".to_owned(),
                cx,
            );
            assert_eq!(s.review_comments().len(), 1);
            s.dispatch_review_comments_to_agent(cx);
            assert!(s.review_comments().is_empty());

            s.stage_or_discard_hunk("apps/gpui-client/src/wm.rs".to_owned(), 0, false, cx);
            let wm_staged = s
                .git_files()
                .iter()
                .find(|f| f.path == "apps/gpui-client/src/wm.rs")
                .map(|f| f.staged)
                .unwrap_or(false);
            assert!(wm_staged, "hunk stage should mark target file staged");
        });
    });

    // 3. Exercise Tree-sitter Editor dirty tracking + SHA-256 CAS write.
    cx.update(|cx| {
        store.update(cx, |s, cx| {
            let original_sha = s.editor_buffer().saved_sha256.clone();
            let updated_code = format!(
                "{}\n// Verified via GPUI Kit headless test\n",
                s.editor_buffer().content
            );
            s.mark_editor_text_edited(updated_code.clone(), cx);
            assert!(s.editor_buffer().dirty);
            s.save_editor_buffer(updated_code, cx);
            assert!(!s.editor_buffer().dirty);
            assert_ne!(s.editor_buffer().saved_sha256, original_sha);
        });
    });

    // 4. Exercise GPU TerminalPanel VT100 offline ANSI shell command execution.
    let term_entity = cx.read(|cx| {
        coord
            .read(cx)
            .panel_by_key("terminal")
            .and_then(|p| p.as_terminal())
            .expect("default workspace must register primary terminal panel")
    });
    cx.update(|cx| {
        term_entity.update(cx, |term, cx| {
            term.send_input_bytes(b"git diff\r", cx);
            let screen = term.plain_contents();
            assert!(
                screen.contains("evaluate_auto_permission") || screen.contains("diff --git"),
                "VT100 terminal screen should render ANSI git diff output, got:\n{screen}"
            );
        });
    });

    // 5. Commit staged changes after git status check.
    cx.update(|cx| {
        store.update(cx, |s, cx| {
            s.commit_changes(
                "feat(gpui): verify atomic diff + editor workflow".to_owned(),
                cx,
            );
            assert!(
                s.status_toast().contains("Committed"),
                "commit_changes should update status toast"
            );
        });
    });
}

#[gpui_kit::test]
async fn multi_window_tear_off_session_pinning_presets_and_close_lifecycle(
    cx: &mut TestAppContext,
) {
    let boot_task = cx.update(|cx| boot_workbench(true, cx));
    let (main_handle, _view) = boot_task.await.expect("boot_workbench should succeed");
    cx.run_until_parked();

    let store = cx.read(WorkbenchStore::global);
    let coord = cx.read(WindowCoordinator::global);

    // 1. Apply Review preset, spawn a second Transcript instance (`transcript:2`), and save custom layout.
    let (spawned_key, saved_layout_name) = cx
        .update_window(main_handle, |_, window, cx| {
            WindowCoordinator::apply_preset(&coord, WorkspacePreset::Review, window, cx);
            let spawned = WindowCoordinator::spawn_panel_in_window(
                &coord,
                MAIN_WINDOW_ID,
                PanelKind::Transcript,
                window,
                cx,
            )
            .expect("spawning transcript:2 should succeed");
            let saved_name = coord
                .update(cx, |wm, cx| wm.save_current_main_layout(cx))
                .expect("saving custom main layout should succeed");

            // Switch away to Terminal preset, then restore saved custom snapshot.
            WindowCoordinator::apply_preset(&coord, WorkspacePreset::TerminalFocus, window, cx);
            WindowCoordinator::restore_saved_layout(&coord, &saved_name, window, cx);
            window.render_frame(cx);
            (spawned, saved_name)
        })
        .expect("preset + save/restore update");

    assert_eq!(spawned_key, "transcript:2");
    cx.read(|cx| {
        let wm = coord.read(cx);
        assert_eq!(wm.active_saved_layout(), Some(saved_layout_name.as_str()));
        let main_ids = collect_dock_panel_ids(
            wm.window_record(MAIN_WINDOW_ID)
                .expect("main record")
                .dock_area
                .read(cx),
        );
        let spawned_pid = wm
            .panel_by_key("transcript:2")
            .expect("transcript:2 registered")
            .panel_id();
        assert!(
            main_ids.contains(&spawned_pid),
            "restored custom snapshot must re-mount live `transcript:2` entity"
        );
    });

    // 2. Drag `changes` panel outside `"main"` window bounds -> tears off into `"popout-1"`.
    let changes_pid = cx.read(|cx| {
        coord
            .read(cx)
            .panel_by_key("changes")
            .expect("changes panel registered")
            .panel_id()
    });

    let popout_wid = cx
        .update_window(main_handle, |_, window, cx| {
            WindowCoordinator::complete_drag_outside_window(
                &coord,
                MAIN_WINDOW_ID,
                changes_pid,
                point(px(-160.0), px(220.0)),
                window,
                cx,
            )
            .expect("releasing tab outside main window must spawn popout-1")
        })
        .expect("tear-off update");

    assert_eq!(popout_wid, "popout-1");
    cx.run_until_parked();

    let popout_handle = cx.read(|cx| {
        let wm = coord.read(cx);
        assert_eq!(wm.window_count(), 2);
        assert_eq!(
            wm.owner_window_of_panel(changes_pid, cx).as_deref(),
            Some("popout-1")
        );
        wm.window_record("popout-1")
            .expect("popout-1 record registered")
            .handle
    });

    cx.update_window(popout_handle, |_, pop_win, cx| {
        pop_win.render_frame(cx);
        assert!(
            pop_win.try_find("titlebar-popout-1").is_some(),
            "popout-1 must render its own self-drawn TitleBar"
        );
    })
    .expect("popout-1 render");

    // 3. Pin `popout-1` to `sess-race-review` while switching `"main"` to `sess-gpui-dock`.
    cx.update(|cx| {
        coord.update(cx, |wm, cx| {
            wm.set_window_pinned_session("popout-1", "sess-race-review".to_owned(), cx);
        });
        store.update(cx, |s, cx| {
            s.select_session("sess-gpui-dock".to_owned(), cx);
        });
    });

    cx.read(|cx| {
        let wm = coord.read(cx);
        assert_eq!(
            wm.effective_session_for_window(MAIN_WINDOW_ID, cx),
            "sess-gpui-dock"
        );
        assert_eq!(
            wm.effective_session_for_window("popout-1", cx),
            "sess-race-review"
        );
    });

    // 4. Close `popout-1` -> verify `changes` panel auto-redocks back into `"main"`.
    cx.update_window(main_handle, |_, window, cx| {
        WindowCoordinator::request_close_window(&coord, "popout-1", window, cx);
    })
    .expect("close popout-1");
    cx.run_until_parked();

    cx.read(|cx| {
        let wm = coord.read(cx);
        assert_eq!(wm.window_count(), 1);
        assert_eq!(
            wm.owner_window_of_panel(changes_pid, cx).as_deref(),
            Some(MAIN_WINDOW_ID),
            "closing popout-1 must auto-redock its panels back into main"
        );
    });

    // 5. Verify `KeepPopoutsAlive` policy: pop out `transcript:2`, close `"main"`, reopen `"main"`, and gather all.
    let transcript2_pid = cx.read(|cx| {
        coord
            .read(cx)
            .panel_by_key("transcript:2")
            .expect("transcript:2")
            .panel_id()
    });

    let popout2_wid = cx
        .update_window(main_handle, |_, window, cx| {
            coord.update(cx, |wm, cx| {
                wm.set_close_policy(MainClosePolicy::KeepPopoutsAlive, cx);
            });
            WindowCoordinator::pop_out_panel(
                &coord,
                MAIN_WINDOW_ID,
                transcript2_pid,
                None,
                window,
                cx,
            )
            .expect("pop_out_panel transcript:2")
        })
        .expect("popout-2 spawn");
    assert_eq!(popout2_wid, "popout-2");
    cx.run_until_parked();

    let popout2_handle = cx.read(|cx| {
        coord
            .read(cx)
            .window_record("popout-2")
            .expect("popout-2 record")
            .handle
    });

    // Close `"main"` while `KeepPopoutsAlive` is active -> `"popout-2"` survives!
    cx.update_window(main_handle, |_, window, cx| {
        WindowCoordinator::request_close_window(&coord, MAIN_WINDOW_ID, window, cx);
    })
    .expect("close main under KeepPopoutsAlive");
    cx.run_until_parked();

    cx.read(|cx| {
        let wm = coord.read(cx);
        assert!(!wm.has_main_window());
        assert_eq!(wm.secondary_window_count(), 1);
    });

    // Reopen `"main"` from surviving `"popout-2"` context and gather all pop-outs back into `"main"`.
    let reopen_task = cx.update(|cx| WindowCoordinator::open_main_window(&coord, cx));
    let (reopened_main, _) = reopen_task.await.expect("reopen main window");
    cx.run_until_parked();

    cx.update_window(popout2_handle, |_, pop2_win, cx| {
        pop2_win.render_frame(cx);
    })
    .ok();

    cx.update_window(reopened_main, |_, main_win, cx| {
        WindowCoordinator::gather_all_popouts_to_main(&coord, main_win, cx);
        main_win.render_frame(cx);
    })
    .expect("gather all popouts into reopened main");
    cx.run_until_parked();

    cx.read(|cx| {
        let wm = coord.read(cx);
        assert!(wm.has_main_window());
        assert_eq!(wm.secondary_window_count(), 0);
        assert_eq!(
            wm.owner_window_of_panel(transcript2_pid, cx).as_deref(),
            Some(MAIN_WINDOW_ID),
            "gather_all_popouts_to_main must merge surviving pop-out panels back into reopened main"
        );
    });
}
