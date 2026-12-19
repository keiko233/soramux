# Soramux GPUI Desktop Workbench (`apps/gpui-client`)

Pure-Rust, GPU-accelerated native desktop client for **Soramux**, built on [`longbridge/gpui-kit` `v1.0.0`](https://github.com/longbridge/gpui-kit) and `soramux-sdk` over the zero-port Unix Domain Socket control plane (`$XDG_RUNTIME_DIR/soramux/soramuxd.sock`).

## Highlights

- **Zero GTK4 / Zero WebView Dependency**: Renders directly through `wgpu` / Vulkan + Wayland or X11 on Linux, Metal on macOS, and DirectX 12 on Windows—eliminating `gdk4-sys` / `gtk4.pc` build failures on Linux workstations.
- **Self-Drawn Custom `TitleBar` (`src/titlebar.rs`)**:
  - Uses `TitleBar::window_options()` (`WindowDecorations::Client` CSD on Linux Wayland/X11, native traffic lights inset on macOS, DirectComposition custom caption on Windows) with self-drawn minimize / maximize / close controls, double-click zoom, window-role pill (`MAIN` vs `POP-OUT #N`), UDS connection badge, `Default` / `Review` / `Terminal` / `Frontend` preset pills, `+Save` custom layout snapshots, per-window `🔗 Follow` vs `📌 Pinned` session binding, `⚡ 120Hz` streaming demo trigger, and Dark/Light theme toggle.
- **Animated Multi-Window `DockArea` Composition & Lifecycle (`src/wm.rs`, `src/workspace.rs`)**:
  - Out-of-the-box `DockSkin` drag ghost (`DragPanelPreview`), animated split/tab drop zone overlay (`DropIndicator`), collapsible Left/Bottom/Right side docks, and smooth resize handles.
  - **Drag-Outside Tear-Off & Cross-Window Combine**: Dragging any `Panel` tab outside its window bounds displays a live tear-off / target-window banner and, on mouse release, either merges directly into another Soramux window under the cursor or spawns an independent OS window (`popout-N`) at the release coordinates.
  - **Multi-Instance Workbench & Lifecycle Policies**: Spawn additional `+Chat`, `+Diff`, `+Edit`, `+Term`, or `+Ctx` instances (`transcript#2`, `terminal#2`, ...), auto-redock panels back into `main` when a pop-out window closes, `↙ Gather` all secondary windows in one click, or switch between `Cascade Quit` and `Keep Pop-outs Alive` (`⌂ Reopen Main`).
- **6 Integrated Workbench Panels (`src/panels/*`)**:
  - **`Sessions`**: Worktree session switcher, `+ New` session creation, runtime/provider badges, and live pending-approval counters.
  - **`Transcript`**: 120Hz incremental `TextViewState::push_str` Markdown + Tree-sitter code streaming (`stream_fade(true)` + `ShimmerText` + `Copy`), expandable Reasoning & stdout-preserving Tool Call cards, inline `AskHuman` approval banner, and `Send` / `Queue` / `Steer` / `Stop` turn controls.
  - **`Changes (Diff)`**: Split & Unified `gpui_kit::component::diff::Diff` (`DiffInlineUnit::Word`), sticky file header actions (`Stage` / `Unstage` / `Edit`), inline `DiffAnnotation` review notes + `Dispatch to Agent`, deterministic per-hunk `+Stage Hunk #N`, and `GitCommit`.
  - **`Editor`**: 200K-line Rope + Tree-sitter `Editor` (`rust`, `typescript`, `javascript`, `json`, `toml`, `bash`, `go`, `python`) with `Ctrl/Cmd+S` SHA-256 CAS `WriteFile`.
  - **`Terminal`**: GPU `Canvas` 80×24 `vt100::Parser` ANSI/TrueColor grid wired to live `/ws/pty` over UDS with an instant offline ANSI shell fallback (`help`, `git status`, `cargo test`, `ls`, `clear`).
  - **`Context & Windows`**: Live Window & Panel Topology Inspector, per-window session pin controls, and worktree/runtime metadata.

## Linux Build Prerequisites (No GTK4 Required)

### Arch Linux

```bash
sudo pacman -S --needed base-devel pkgconf libx11 libxkbcommon wayland vulkan-icd-loader fontconfig freetype2
```

### Ubuntu / Debian

```bash
sudo apt-get install -y build-essential pkg-config libx11-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan1 libfontconfig1-dev libfreetype-dev
```

## Running `soramuxd` + `soramux-gpui-client`

```bash
# Terminal 1: Start the zero-port UDS Soramux daemon
cargo run -p soramux-daemon

# Terminal 2: Launch the GPUI Kit 1.0 desktop workbench (auto-connects to UDS, or falls back to interactive showcase)
cargo run --manifest-path apps/gpui-client/Cargo.toml

# Force interactive offline showcase mode (120Hz streaming, multi-window tear-off, Diff, Editor, VT100 shell)
cargo run --manifest-path apps/gpui-client/Cargo.toml -- --demo
```

## Verification

```bash
cd apps/gpui-client
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```
