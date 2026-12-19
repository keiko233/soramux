//! Multi-window `DockArea` coordinator, live `Entity<Panel>` tear-off & sibling
//! transfer engine, custom layout snapshot storage, and window lifecycle manager.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Axis, Bounds, Context, Entity, Global, Pixels, Point,
    Size, Task, TaskExt as _, Window, WindowBounds, WindowKind, WindowOptions,
    component::{
        TitleBar,
        dock::{
            BasePanelView, DockArea, DockLayout, DockPlacement, DockSkin, PaneNode, PaneRef,
            PanelId, panel_handle,
        },
    },
    point, px, size,
};

use crate::{
    model::{MAIN_WINDOW_ID, MainClosePolicy, PanelKind, WindowRole, WorkspacePreset},
    panels::{
        PanelSlotMeta, PanelWindowBridge, WindowOverviewSnapshot, changes::ChangesPanel,
        context::ContextPanel, editor::EditorPanel, sessions::SessionsPanel,
        terminal::TerminalPanel, transcript::TranscriptPanel,
    },
    store::WorkbenchStore,
    workspace::WorkspaceWindowView,
};

pub const DOCK_LAYOUT_VERSION: usize = 1;

/// Type-erased live panel entity wrapper preserving concrete GPUI `Entity<P>` handles
/// across tear-offs, sibling window transfers, and pop-out auto-redocking.
#[derive(Clone)]
pub enum RegisteredPanel {
    Sessions(Entity<SessionsPanel>, PanelSlotMeta),
    Transcript(Entity<TranscriptPanel>, PanelSlotMeta),
    Changes(Entity<ChangesPanel>, PanelSlotMeta),
    Editor(Entity<EditorPanel>, PanelSlotMeta),
    Terminal(Entity<TerminalPanel>, PanelSlotMeta),
    Context(Entity<ContextPanel>, PanelSlotMeta),
}

impl RegisteredPanel {
    fn meta(&self) -> &PanelSlotMeta {
        match self {
            Self::Sessions(_, m)
            | Self::Transcript(_, m)
            | Self::Changes(_, m)
            | Self::Editor(_, m)
            | Self::Terminal(_, m)
            | Self::Context(_, m) => m,
        }
    }

    pub fn panel_id(&self) -> PanelId {
        match self {
            Self::Sessions(e, _) => PanelId::from(e.entity_id()),
            Self::Transcript(e, _) => PanelId::from(e.entity_id()),
            Self::Changes(e, _) => PanelId::from(e.entity_id()),
            Self::Editor(e, _) => PanelId::from(e.entity_id()),
            Self::Terminal(e, _) => panel_id_of(&e.entity_id()),
            Self::Context(e, _) => PanelId::from(e.entity_id()),
        }
    }

    pub fn panel_key(&self, _cx: &App) -> String {
        self.meta().panel_key().to_owned()
    }

    pub fn kind(&self, _cx: &App) -> PanelKind {
        self.meta().kind()
    }

    pub fn window_id(&self, _cx: &App) -> String {
        self.meta().window_id()
    }

    pub fn set_window_id(&self, next_wid: &str, cx: &mut App) {
        self.meta().set_window_id(next_wid.to_owned());
        match self {
            Self::Sessions(e, _) => e.update(cx, |_, cx| cx.notify()),
            Self::Transcript(e, _) => e.update(cx, |_, cx| cx.notify()),
            Self::Changes(e, _) => e.update(cx, |_, cx| cx.notify()),
            Self::Editor(e, _) => e.update(cx, |_, cx| cx.notify()),
            Self::Terminal(e, _) => e.update(cx, |_, cx| cx.notify()),
            Self::Context(e, _) => e.update(cx, |_, cx| cx.notify()),
        }
    }

    pub fn dock_handle(&self) -> std::sync::Arc<dyn BasePanelView> {
        match self {
            Self::Sessions(e, _) => panel_handle(e.clone()),
            Self::Transcript(e, _) => panel_handle(e.clone()),
            Self::Changes(e, _) => panel_handle(e.clone()),
            Self::Editor(e, _) => panel_handle(e.clone()),
            Self::Terminal(e, _) => panel_handle(e.clone()),
            Self::Context(e, _) => panel_handle(e.clone()),
        }
    }

    pub fn remove_from_dock(
        &self,
        area: &mut DockArea,
        window: &mut Window,
        cx: &mut Context<DockArea>,
    ) {
        match self {
            Self::Sessions(e, _) => area.remove_panel(e.clone(), window, cx),
            Self::Transcript(e, _) => area.remove_panel(e.clone(), window, cx),
            Self::Changes(e, _) => area.remove_panel(e.clone(), window, cx),
            Self::Editor(e, _) => area.remove_panel(e.clone(), window, cx),
            Self::Terminal(e, _) => area.remove_panel(e.clone(), window, cx),
            Self::Context(e, _) => area.remove_panel(e.clone(), window, cx),
        }
    }

    pub fn as_terminal(&self) -> Option<Entity<TerminalPanel>> {
        match self {
            Self::Terminal(e, _) => Some(e.clone()),
            _ => None,
        }
    }

    pub fn as_transcript(&self) -> Option<Entity<TranscriptPanel>> {
        match self {
            Self::Transcript(e, _) => Some(e.clone()),
            _ => None,
        }
    }

    pub fn as_changes(&self) -> Option<Entity<ChangesPanel>> {
        match self {
            Self::Changes(e, _) => Some(e.clone()),
            _ => None,
        }
    }

    pub fn as_editor(&self) -> Option<Entity<EditorPanel>> {
        match self {
            Self::Editor(e, _) => Some(e.clone()),
            _ => None,
        }
    }
}

fn panel_id_of(eid: &gpui_kit::EntityId) -> PanelId {
    PanelId::from(*eid)
}

#[derive(Clone, Debug)]
pub enum SavedPaneNode {
    Split {
        axis: Axis,
        children: Vec<(SavedPaneNode, Option<Pixels>)>,
    },
    Tabs {
        panel_keys: Vec<String>,
        active_ix: usize,
    },
}

#[derive(Clone, Debug)]
pub struct SavedSideDock {
    pub placement: DockPlacement,
    pub size: Pixels,
    pub open: bool,
    pub root: SavedPaneNode,
}

#[derive(Clone, Debug)]
pub struct SavedLayoutSnapshot {
    pub name: String,
    pub center: SavedPaneNode,
    pub side_docks: Vec<SavedSideDock>,
}

#[derive(Clone)]
pub struct ManagedWindowRecord {
    pub window_id: String,
    pub role: WindowRole,
    pub handle: AnyWindowHandle,
    pub dock_area: Entity<DockArea>,
    pub skin: Rc<DockSkin>,
    pub follow_active_session: bool,
    pub pinned_session_id: String,
    pub self_drawn_controls: bool,
    pub inspector_open: bool,
}

struct GlobalWindowCoordinator(Entity<WindowCoordinator>);
impl Global for GlobalWindowCoordinator {}

pub struct WindowCoordinator {
    store: Entity<WorkbenchStore>,
    windows: BTreeMap<String, ManagedWindowRecord>,
    panels: BTreeMap<PanelId, RegisteredPanel>,
    key_to_id: BTreeMap<String, PanelId>,
    instance_counters: BTreeMap<PanelKind, u32>,
    active_preset: WorkspacePreset,
    saved_layouts: Vec<SavedLayoutSnapshot>,
    active_saved_layout: Option<String>,
    close_policy: MainClosePolicy,
    next_popout_number: u32,
    next_saved_number: u32,
    claimed_drag_panel: Option<PanelId>,
    suppress_close_hook: bool,
    bridge_cache: Rc<RefCell<Vec<WindowOverviewSnapshot>>>,
    bridge_busy: Rc<Cell<bool>>,
}

struct BridgeBusyGuard(Rc<Cell<bool>>);

impl BridgeBusyGuard {
    fn enter(flag: &Rc<Cell<bool>>) -> Self {
        flag.set(true);
        Self(flag.clone())
    }
}

impl Drop for BridgeBusyGuard {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

impl WindowCoordinator {
    pub fn init_global(store: Entity<WorkbenchStore>, cx: &mut App) -> Entity<Self> {
        if let Some(existing) = cx.try_global::<GlobalWindowCoordinator>() {
            return existing.0.clone();
        }
        let bridge_cache = Rc::new(RefCell::new(Vec::new()));
        let bridge_busy = Rc::new(Cell::new(false));
        let cache_for_bridge = bridge_cache.clone();
        let busy_for_bridge = bridge_busy.clone();

        let coordinator = cx.new(|_| Self {
            store,
            windows: BTreeMap::new(),
            panels: BTreeMap::new(),
            key_to_id: BTreeMap::new(),
            instance_counters: BTreeMap::new(),
            active_preset: WorkspacePreset::Default,
            saved_layouts: Vec::new(),
            active_saved_layout: None,
            close_policy: MainClosePolicy::CascadeQuit,
            next_popout_number: 1,
            next_saved_number: 1,
            claimed_drag_panel: None,
            suppress_close_hook: false,
            bridge_cache,
            bridge_busy,
        });
        cx.set_global(GlobalWindowCoordinator(coordinator.clone()));

        let snap_coord = coordinator.clone();
        let pop_coord = coordinator.clone();
        let xfer_coord = coordinator.clone();
        cx.set_global(PanelWindowBridge {
            snapshots: Rc::new(move |cx| {
                if busy_for_bridge.get() {
                    cache_for_bridge.borrow().clone()
                } else {
                    let snaps = snap_coord.read(cx).window_snapshots(cx);
                    *cache_for_bridge.borrow_mut() = snaps.clone();
                    snaps
                }
            }),
            on_popout: Rc::new(move |src_wid, panel_id, window, cx| {
                Self::pop_out_panel(&pop_coord, &src_wid, panel_id, None, window, cx);
            }),
            on_transfer: Rc::new(move |src_wid, dst_wid, panel_id, window, cx| {
                Self::transfer_panel(&xfer_coord, &src_wid, &dst_wid, panel_id, window, cx);
            }),
        });

        coordinator
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalWindowCoordinator>().0.clone()
    }

    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalWindowCoordinator>()
            .map(|g| g.0.clone())
    }

    pub fn store(&self) -> &Entity<WorkbenchStore> {
        &self.store
    }

    pub fn active_preset(&self) -> WorkspacePreset {
        self.active_preset
    }

    pub fn active_saved_layout(&self) -> Option<&str> {
        self.active_saved_layout.as_deref()
    }

    pub fn saved_layouts(&self) -> &[SavedLayoutSnapshot] {
        &self.saved_layouts
    }

    pub fn close_policy(&self) -> MainClosePolicy {
        self.close_policy
    }

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    pub fn has_main_window(&self) -> bool {
        self.windows.contains_key(MAIN_WINDOW_ID)
    }

    pub fn secondary_window_count(&self) -> usize {
        self.windows
            .keys()
            .filter(|id| id.as_str() != MAIN_WINDOW_ID)
            .count()
    }

    pub fn window_record(&self, window_id: &str) -> Option<&ManagedWindowRecord> {
        self.windows.get(window_id)
    }

    pub fn panel_by_id(&self, panel_id: PanelId) -> Option<&RegisteredPanel> {
        self.panels.get(&panel_id)
    }

    pub fn panel_by_key(&self, panel_key: &str) -> Option<&RegisteredPanel> {
        let id = self.key_to_id.get(panel_key)?;
        self.panels.get(id)
    }

    pub fn owner_window_of_panel(&self, panel_id: PanelId, cx: &App) -> Option<String> {
        for (wid, rec) in &self.windows {
            if collect_dock_panel_ids(rec.dock_area.read(cx)).contains(&panel_id) {
                return Some(wid.clone());
            }
        }
        None
    }

    pub fn effective_session_for_window(&self, window_id: &str, cx: &App) -> String {
        if let Some(rec) = self.windows.get(window_id)
            && !rec.follow_active_session
            && !rec.pinned_session_id.is_empty()
        {
            return rec.pinned_session_id.clone();
        }
        self.store.read(cx).active_session_id().to_owned()
    }

    pub fn window_snapshots(&self, cx: &App) -> Vec<WindowOverviewSnapshot> {
        let active_sid = self.store.read(cx).active_session_id().to_owned();
        let mut list: Vec<WindowOverviewSnapshot> = self
            .windows
            .values()
            .map(|rec| {
                let ids = collect_dock_panel_ids(rec.dock_area.read(cx));
                let panel_keys = ids
                    .into_iter()
                    .filter_map(|pid| self.panels.get(&pid).map(|p| p.panel_key(cx)))
                    .collect();
                let session_id = if rec.follow_active_session || rec.pinned_session_id.is_empty() {
                    active_sid.clone()
                } else {
                    rec.pinned_session_id.clone()
                };
                WindowOverviewSnapshot {
                    window_id: rec.window_id.clone(),
                    badge: rec.role.badge(),
                    session_id,
                    follow_active_session: rec.follow_active_session,
                    panel_keys,
                }
            })
            .collect();
        list.sort_by(|a, b| {
            let a_main = a.window_id == MAIN_WINDOW_ID;
            let b_main = b.window_id == MAIN_WINDOW_ID;
            b_main
                .cmp(&a_main)
                .then_with(|| a.window_id.cmp(&b.window_id))
        });
        list
    }

    pub fn build_window_options(
        bounds: Option<Bounds<Pixels>>,
        min_size: Size<Pixels>,
        cx: &App,
    ) -> WindowOptions {
        let default_size = size(px(1440.0), px(900.0));
        let resolved_bounds = bounds.unwrap_or_else(|| {
            let mut target = default_size;
            if let Some(display) = cx.primary_display() {
                let ds = display.bounds().size;
                target.width = target.width.min(ds.width * 0.88);
                target.height = target.height.min(ds.height * 0.88);
            }
            Bounds::centered(None, target, cx)
        });

        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(resolved_bounds)),
            window_min_size: Some(min_size),
            #[cfg(target_os = "linux")]
            window_background: gpui_kit::WindowBackgroundAppearance::Transparent,
            #[cfg(target_os = "linux")]
            window_decorations: Some(gpui_kit::WindowDecorations::Client),
            kind: WindowKind::Normal,
            ..TitleBar::window_options()
        }
    }

    pub fn open_main_window(
        coordinator: &Entity<Self>,
        cx: &mut App,
    ) -> Task<anyhow::Result<(AnyWindowHandle, Entity<WorkspaceWindowView>)>> {
        let options = Self::build_window_options(None, size(px(760.0), px(520.0)), cx);
        let coord = coordinator.clone();
        let store = coordinator.read(cx).store.clone();

        gpui_kit::open_window(options, cx, move |window, cx| {
            window.set_window_title("Soramux Workbench — GPUI Kit 1.0");
            let (dock_area, skin) =
                DockSkin::dock_area("soramux-main-dock", Some(DOCK_LAYOUT_VERSION), window, cx);
            let handle = window.window_handle();
            let active_sid = store.read(cx).active_session_id().to_owned();

            coord.update(cx, |wm, cx| {
                wm.windows.insert(
                    MAIN_WINDOW_ID.to_owned(),
                    ManagedWindowRecord {
                        window_id: MAIN_WINDOW_ID.to_owned(),
                        role: WindowRole::Main,
                        handle,
                        dock_area: dock_area.clone(),
                        skin: skin.clone(),
                        follow_active_session: true,
                        pinned_session_id: active_sid,
                        self_drawn_controls: true,
                        inspector_open: false,
                    },
                );
                let preset = wm.active_preset;
                wm.install_preset_on_main(preset, window, cx);
            });

            Self::install_os_close_hook(&coord, MAIN_WINDOW_ID.to_owned(), window, cx);

            cx.new(|cx| {
                WorkspaceWindowView::new(
                    MAIN_WINDOW_ID.to_owned(),
                    store,
                    coord,
                    dock_area,
                    skin,
                    window,
                    cx,
                )
            })
        })
    }

    pub fn open_popout_with_panels(
        coordinator: &Entity<Self>,
        panels: Vec<RegisteredPanel>,
        origin_hint: Option<Point<Pixels>>,
        cx: &mut App,
    ) -> String {
        let (window_id, role, inherited_sid) = coordinator.update(cx, |wm, cx| {
            let num = wm.next_popout_number;
            wm.next_popout_number += 1;
            let wid = format!("popout-{num}");
            let sid = wm.store.read(cx).active_session_id().to_owned();
            (wid, WindowRole::Popout { number: num }, sid)
        });

        for panel in &panels {
            panel.set_window_id(&window_id, cx);
        }

        let pop_size = size(px(920.0), px(640.0));
        let pop_bounds = origin_hint
            .map(|origin| Bounds::new(origin, pop_size))
            .or_else(|| {
                let offset = px(36.0 * (role_number(role) as f32));
                let mut centered = Bounds::centered(None, pop_size, cx);
                centered.origin.x += offset;
                centered.origin.y += offset * 0.6;
                Some(centered)
            });

        let options = Self::build_window_options(pop_bounds, size(px(520.0), px(380.0)), cx);
        let coord = coordinator.clone();
        let store = coordinator.read(cx).store.clone();
        let wid_for_build = window_id.clone();

        gpui_kit::open_window(options, cx, move |window, cx| {
            window.set_window_title(&format!("Soramux · {}", role.badge()));
            let dock_id = format!("soramux-{wid_for_build}-dock");
            let (dock_area, skin) =
                DockSkin::dock_area(dock_id, Some(DOCK_LAYOUT_VERSION), window, cx);
            let handle = window.window_handle();

            let mut tabs = DockLayout::tabs();
            for panel in &panels {
                tabs = tabs.panel_view(panel.dock_handle(), cx);
            }
            let center = DockLayout::h_split().child(tabs, None);
            dock_area.update(cx, |area, cx| {
                area.set_center(center, window, cx);
            });

            coord.update(cx, |wm, cx| {
                wm.windows.insert(
                    wid_for_build.clone(),
                    ManagedWindowRecord {
                        window_id: wid_for_build.clone(),
                        role,
                        handle,
                        dock_area: dock_area.clone(),
                        skin: skin.clone(),
                        follow_active_session: true,
                        pinned_session_id: inherited_sid,
                        self_drawn_controls: true,
                        inspector_open: false,
                    },
                );
                cx.notify();
            });

            Self::install_os_close_hook(&coord, wid_for_build.clone(), window, cx);

            cx.new(|cx| {
                WorkspaceWindowView::new(wid_for_build, store, coord, dock_area, skin, window, cx)
            })
        })
        .detach_and_log_err(cx);

        coordinator.update(cx, |wm, cx| {
            wm.store.update(cx, |s, cx| {
                s.set_status_toast(format!("Opened secondary workspace `{window_id}`"), cx);
            });
            cx.notify();
        });

        window_id
    }

    fn ensure_panel_by_key(
        &mut self,
        panel_key: &str,
        window_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> RegisteredPanel {
        *self.bridge_cache.borrow_mut() = self.window_snapshots(cx);
        let _busy = BridgeBusyGuard::enter(&self.bridge_busy);
        if let Some(&pid) = self.key_to_id.get(panel_key)
            && let Some(existing) = self.panels.get(&pid).cloned()
        {
            existing.set_window_id(window_id, cx);
            return existing;
        }

        let (kind, instance_opt) = PanelKind::parse_panel_key(panel_key);
        let instance_num = instance_opt.unwrap_or(1);
        let entry = self.instance_counters.entry(kind).or_insert(0);
        if instance_num > *entry {
            *entry = instance_num;
        }

        let store = self.store.clone();
        let key_owned = panel_key.to_owned();
        let wid_owned = window_id.to_owned();
        let panel = match kind {
            PanelKind::Sessions => {
                let e = cx.new(|cx| SessionsPanel::new(key_owned.clone(), wid_owned, store, cx));
                let m = e.read(cx).meta().clone();
                RegisteredPanel::Sessions(e, m)
            }
            PanelKind::Transcript => {
                let e = cx.new(|cx| {
                    TranscriptPanel::new(key_owned.clone(), wid_owned, store, window, cx)
                });
                let m = e.read(cx).meta().clone();
                RegisteredPanel::Transcript(e, m)
            }
            PanelKind::Changes => {
                let e =
                    cx.new(|cx| ChangesPanel::new(key_owned.clone(), wid_owned, store, window, cx));
                let m = e.read(cx).meta().clone();
                RegisteredPanel::Changes(e, m)
            }
            PanelKind::Editor => {
                let e =
                    cx.new(|cx| EditorPanel::new(key_owned.clone(), wid_owned, store, window, cx));
                let m = e.read(cx).meta().clone();
                RegisteredPanel::Editor(e, m)
            }
            PanelKind::Terminal => {
                let e = cx
                    .new(|cx| TerminalPanel::new(key_owned.clone(), wid_owned, store, window, cx));
                let m = e.read(cx).meta().clone();
                RegisteredPanel::Terminal(e, m)
            }
            PanelKind::Context => {
                let e = cx.new(|cx| ContextPanel::new(key_owned.clone(), wid_owned, store, cx));
                let m = e.read(cx).meta().clone();
                RegisteredPanel::Context(e, m)
            }
        };

        let pid = panel.panel_id();
        self.key_to_id.insert(key_owned, pid);
        self.panels.insert(pid, panel.clone());
        panel
    }

    fn allocate_next_panel_key(&mut self, kind: PanelKind) -> String {
        let count = self.instance_counters.entry(kind).or_insert(0);
        *count += 1;
        if *count == 1 && !self.key_to_id.contains_key(kind.slug()) {
            kind.slug().to_owned()
        } else {
            loop {
                let candidate = format!("{}:{}", kind.slug(), *count);
                if !self.key_to_id.contains_key(&candidate) {
                    return candidate;
                }
                *count += 1;
            }
        }
    }

    pub fn spawn_panel_in_window(
        coordinator: &Entity<Self>,
        window_id: &str,
        kind: PanelKind,
        current_window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        let (target_handle, dock_area) = {
            let wm = coordinator.read(cx);
            let rec = wm.windows.get(window_id)?;
            (rec.handle, rec.dock_area.clone())
        };

        let coord = coordinator.clone();
        let wid_owned = window_id.to_owned();
        with_target_window(target_handle, current_window, cx, |target_win, cx| {
            let (panel_key, panel) = coord.update(cx, |wm, cx| {
                let key = wm.allocate_next_panel_key(kind);
                let panel = wm.ensure_panel_by_key(&key, &wid_owned, target_win, cx);
                (key, panel)
            });

            let placement = match kind {
                PanelKind::Terminal if wid_owned == MAIN_WINDOW_ID => DockPlacement::Bottom,
                PanelKind::Context if wid_owned == MAIN_WINDOW_ID => DockPlacement::Right,
                _ => DockPlacement::Center,
            };
            let default_size = match placement {
                DockPlacement::Bottom => Some(px(230.0)),
                DockPlacement::Right => Some(px(300.0)),
                DockPlacement::Left => Some(px(260.0)),
                DockPlacement::Center => None,
            };

            dock_area.update(cx, |area, cx| {
                area.add_panel_view(panel.dock_handle(), placement, default_size, target_win, cx);
                if placement != DockPlacement::Center {
                    area.set_dock_collapsible(placement, true, target_win, cx);
                }
            });

            coord.update(cx, |wm, cx| {
                wm.store.update(cx, |s, cx| {
                    s.set_status_toast(format!("Spawned `{panel_key}` in `{wid_owned}`"), cx);
                });
                cx.notify();
            });
            panel_key
        })
    }

    pub fn spawn_new_popout_window(
        coordinator: &Entity<Self>,
        kind: PanelKind,
        current_window: &mut Window,
        cx: &mut App,
    ) -> String {
        let panel = coordinator.update(cx, |wm, cx| {
            let key = wm.allocate_next_panel_key(kind);
            wm.ensure_panel_by_key(&key, MAIN_WINDOW_ID, current_window, cx)
        });
        Self::open_popout_with_panels(coordinator, vec![panel], None, cx)
    }

    pub fn pop_out_panel(
        coordinator: &Entity<Self>,
        source_window_id: &str,
        panel_id: PanelId,
        origin_hint: Option<Point<Pixels>>,
        current_window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        let (src_handle, src_dock, panel) = {
            let wm = coordinator.read(cx);
            let rec = wm.windows.get(source_window_id)?;
            let ids = collect_dock_panel_ids(rec.dock_area.read(cx));
            if !ids.contains(&panel_id) || ids.len() <= 1 {
                return None;
            }
            let panel = wm.panels.get(&panel_id)?.clone();
            (rec.handle, rec.dock_area.clone(), panel)
        };

        with_target_window(src_handle, current_window, cx, |src_win, cx| {
            src_dock.update(cx, |area, cx| {
                panel.remove_from_dock(area, src_win, cx);
            });
        })?;

        let new_wid = Self::open_popout_with_panels(coordinator, vec![panel], origin_hint, cx);
        Some(new_wid)
    }

    pub fn transfer_panel(
        coordinator: &Entity<Self>,
        source_window_id: &str,
        target_window_id: &str,
        panel_id: PanelId,
        current_window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if source_window_id == target_window_id {
            return false;
        }

        let (src_handle, src_dock, dst_handle, dst_dock, panel, src_count) = {
            let wm = coordinator.read(cx);
            let Some(src_rec) = wm.windows.get(source_window_id) else {
                return false;
            };
            let Some(dst_rec) = wm.windows.get(target_window_id) else {
                return false;
            };
            let src_ids = collect_dock_panel_ids(src_rec.dock_area.read(cx));
            if !src_ids.contains(&panel_id) {
                return false;
            }
            if source_window_id == MAIN_WINDOW_ID && src_ids.len() <= 1 {
                return false;
            }
            let Some(panel) = wm.panels.get(&panel_id).cloned() else {
                return false;
            };
            (
                src_rec.handle,
                src_rec.dock_area.clone(),
                dst_rec.handle,
                dst_rec.dock_area.clone(),
                panel,
                src_ids.len(),
            )
        };

        with_target_window(src_handle, current_window, cx, |src_win, cx| {
            src_dock.update(cx, |area, cx| {
                panel.remove_from_dock(area, src_win, cx);
            });
        });

        panel.set_window_id(target_window_id, cx);
        let panel_key = panel.panel_key(cx);
        with_target_window(dst_handle, current_window, cx, |dst_win, cx| {
            dst_dock.update(cx, |area, cx| {
                area.add_panel_view(
                    panel.dock_handle(),
                    DockPlacement::Center,
                    None,
                    dst_win,
                    cx,
                );
            });
        });

        if source_window_id != MAIN_WINDOW_ID && src_count <= 1 {
            Self::close_secondary_window_handle(coordinator, source_window_id, src_handle, cx);
        }

        let dst_owned = target_window_id.to_owned();
        coordinator.update(cx, |wm, cx| {
            wm.claimed_drag_panel = Some(panel_id);
            wm.store.update(cx, |s, cx| {
                s.set_status_toast(format!("Docked `{panel_key}` into `{dst_owned}`"), cx);
            });
            cx.notify();
        });
        true
    }

    pub fn complete_cross_window_drop(
        coordinator: &Entity<Self>,
        target_window_id: &str,
        panel_id: PanelId,
        current_window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(owner_wid) = coordinator.read(cx).owner_window_of_panel(panel_id, cx) else {
            return false;
        };
        if owner_wid == target_window_id {
            return false;
        }
        Self::transfer_panel(
            coordinator,
            &owner_wid,
            target_window_id,
            panel_id,
            current_window,
            cx,
        )
    }

    pub fn complete_drag_outside_window(
        coordinator: &Entity<Self>,
        source_window_id: &str,
        panel_id: PanelId,
        release_local_pos: Point<Pixels>,
        current_window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        let already_claimed = coordinator.update(cx, |wm, _| {
            if wm.claimed_drag_panel == Some(panel_id) {
                wm.claimed_drag_panel = None;
                true
            } else {
                false
            }
        });
        if already_claimed {
            return None;
        }

        let src_bounds = current_window.bounds();
        let screen_pt = point(
            src_bounds.origin.x + release_local_pos.x,
            src_bounds.origin.y + release_local_pos.y,
        );

        let other_windows: Vec<(String, AnyWindowHandle)> = coordinator
            .read(cx)
            .windows
            .values()
            .filter(|w| w.window_id != source_window_id)
            .map(|w| (w.window_id.clone(), w.handle))
            .collect();

        for (other_wid, other_handle) in other_windows {
            let hit = other_handle
                .update(cx, |_, other_win, _| {
                    other_win.bounds().contains(&screen_pt)
                })
                .unwrap_or(false);
            if hit
                && Self::transfer_panel(
                    coordinator,
                    source_window_id,
                    &other_wid,
                    panel_id,
                    current_window,
                    cx,
                )
            {
                return Some(other_wid);
            }
        }

        Self::pop_out_panel(
            coordinator,
            source_window_id,
            panel_id,
            Some(screen_pt),
            current_window,
            cx,
        )
    }

    pub fn gather_all_popouts_to_main(
        coordinator: &Entity<Self>,
        current_window: &mut Window,
        cx: &mut App,
    ) {
        if !coordinator.read(cx).has_main_window() {
            return;
        }
        let popouts: Vec<(String, AnyWindowHandle, Vec<PanelId>)> = {
            let wm = coordinator.read(cx);
            wm.windows
                .values()
                .filter(|w| w.window_id != MAIN_WINDOW_ID)
                .map(|w| {
                    (
                        w.window_id.clone(),
                        w.handle,
                        collect_dock_panel_ids(w.dock_area.read(cx)),
                    )
                })
                .collect()
        };
        if popouts.is_empty() {
            return;
        }

        let (main_handle, main_dock) = {
            let wm = coordinator.read(cx);
            let Some(main_rec) = wm.windows.get(MAIN_WINDOW_ID) else {
                return;
            };
            (main_rec.handle, main_rec.dock_area.clone())
        };

        let mut moved = 0usize;
        for (pop_wid, pop_handle, pids) in popouts {
            let panels: Vec<RegisteredPanel> = {
                let wm = coordinator.read(cx);
                pids.into_iter()
                    .filter_map(|pid| wm.panels.get(&pid).cloned())
                    .collect()
            };

            with_target_window(pop_handle, current_window, cx, |pop_win, cx| {
                if let Some(pop_dock) = coordinator
                    .read(cx)
                    .windows
                    .get(&pop_wid)
                    .map(|r| r.dock_area.clone())
                {
                    pop_dock.update(cx, |area, cx| {
                        for p in &panels {
                            p.remove_from_dock(area, pop_win, cx);
                        }
                    });
                }
            });

            for p in &panels {
                p.set_window_id(MAIN_WINDOW_ID, cx);
            }
            with_target_window(main_handle, current_window, cx, |main_win, cx| {
                main_dock.update(cx, |area, cx| {
                    for p in &panels {
                        area.add_panel_view(
                            p.dock_handle(),
                            DockPlacement::Center,
                            None,
                            main_win,
                            cx,
                        );
                        moved += 1;
                    }
                });
            });

            Self::close_secondary_window_handle(coordinator, &pop_wid, pop_handle, cx);
        }

        coordinator.update(cx, |wm, cx| {
            wm.store.update(cx, |s, cx| {
                s.set_status_toast(format!("Gathered {moved} panel(s) back into MAIN"), cx);
            });
            cx.notify();
        });
    }

    pub fn apply_preset(
        coordinator: &Entity<Self>,
        preset: WorkspacePreset,
        current_window: &mut Window,
        cx: &mut App,
    ) {
        let Some(main_handle) = coordinator
            .read(cx)
            .windows
            .get(MAIN_WINDOW_ID)
            .map(|r| r.handle)
        else {
            return;
        };

        let coord = coordinator.clone();
        with_target_window(main_handle, current_window, cx, |main_win, cx| {
            coord.update(cx, |wm, cx| {
                wm.install_preset_on_main(preset, main_win, cx);
                wm.store.update(cx, |s, cx| {
                    s.set_status_toast(
                        format!("Applied `{}` workspace preset", preset.label()),
                        cx,
                    );
                });
                cx.notify();
            });
        });
    }

    fn panel_available_for_main(&self, panel_key: &str, cx: &App) -> bool {
        let Some(&pid) = self.key_to_id.get(panel_key) else {
            return true;
        };
        for (wid, rec) in &self.windows {
            if wid != MAIN_WINDOW_ID
                && collect_dock_panel_ids(rec.dock_area.read(cx)).contains(&pid)
            {
                return false;
            }
        }
        true
    }

    fn install_preset_on_main(
        &mut self,
        preset: WorkspacePreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_preset = preset;
        self.active_saved_layout = None;

        let Some(dock_area) = self
            .windows
            .get(MAIN_WINDOW_ID)
            .map(|r| r.dock_area.clone())
        else {
            return;
        };

        let sessions = self
            .panel_available_for_main("sessions", cx)
            .then(|| self.ensure_panel_by_key("sessions", MAIN_WINDOW_ID, window, cx));
        let transcript = self
            .panel_available_for_main("transcript", cx)
            .then(|| self.ensure_panel_by_key("transcript", MAIN_WINDOW_ID, window, cx));
        let changes = self
            .panel_available_for_main("changes", cx)
            .then(|| self.ensure_panel_by_key("changes", MAIN_WINDOW_ID, window, cx));
        let editor = self
            .panel_available_for_main("editor", cx)
            .then(|| self.ensure_panel_by_key("editor", MAIN_WINDOW_ID, window, cx));
        let terminal = self
            .panel_available_for_main("terminal", cx)
            .then(|| self.ensure_panel_by_key("terminal", MAIN_WINDOW_ID, window, cx));
        let context = self
            .panel_available_for_main("context", cx)
            .then(|| self.ensure_panel_by_key("context", MAIN_WINDOW_ID, window, cx));

        match preset {
            WorkspacePreset::Default => {
                let left_center = match transcript {
                    Some(t) => t,
                    None => self.ensure_panel_by_key("transcript:main", MAIN_WINDOW_ID, window, cx),
                };
                let mut right_tabs = DockLayout::tabs();
                let mut has_right = false;
                if let Some(ch) = changes {
                    right_tabs = right_tabs.panel_view(ch.dock_handle(), cx);
                    has_right = true;
                }
                if let Some(ed) = editor {
                    right_tabs = right_tabs.panel_view(ed.dock_handle(), cx);
                    has_right = true;
                }
                let mut center = DockLayout::h_split().child(
                    DockLayout::tabs().panel_view(left_center.dock_handle(), cx),
                    None,
                );
                if has_right {
                    center = center.child(right_tabs, Some(px(520.0)));
                }

                dock_area.update(cx, |area, cx| {
                    area.set_center(center, window, cx);
                    Self::configure_optional_dock(
                        area,
                        DockPlacement::Left,
                        sessions.as_ref(),
                        px(250.0),
                        true,
                        window,
                        cx,
                    );
                    Self::configure_optional_dock(
                        area,
                        DockPlacement::Bottom,
                        terminal.as_ref(),
                        px(220.0),
                        true,
                        window,
                        cx,
                    );
                    Self::configure_optional_dock(
                        area,
                        DockPlacement::Right,
                        context.as_ref(),
                        px(280.0),
                        false,
                        window,
                        cx,
                    );
                });
            }
            WorkspacePreset::Review => {
                let mut center = DockLayout::h_split();
                let mut added = false;
                if let Some(ch) = changes {
                    center =
                        center.child(DockLayout::tabs().panel_view(ch.dock_handle(), cx), None);
                    added = true;
                }
                if let Some(ed) = editor {
                    center = center.child(
                        DockLayout::tabs().panel_view(ed.dock_handle(), cx),
                        Some(px(480.0)),
                    );
                    added = true;
                }
                if !added {
                    let fb = match transcript.clone() {
                        Some(t) => t,
                        None => {
                            self.ensure_panel_by_key("transcript:main", MAIN_WINDOW_ID, window, cx)
                        }
                    };
                    center =
                        center.child(DockLayout::tabs().panel_view(fb.dock_handle(), cx), None);
                }

                dock_area.update(cx, |area, cx| {
                    area.set_center(center, window, cx);
                    Self::configure_optional_dock(
                        area,
                        DockPlacement::Left,
                        sessions.as_ref(),
                        px(230.0),
                        true,
                        window,
                        cx,
                    );
                    Self::configure_optional_dock(
                        area,
                        DockPlacement::Right,
                        transcript.as_ref(),
                        px(420.0),
                        true,
                        window,
                        cx,
                    );
                    Self::configure_optional_dock(
                        area,
                        DockPlacement::Bottom,
                        terminal.as_ref(),
                        px(190.0),
                        false,
                        window,
                        cx,
                    );
                });
            }
            WorkspacePreset::TerminalFocus => {
                let mut center = DockLayout::h_split();
                let mut added = false;
                if let Some(term) = terminal {
                    center =
                        center.child(DockLayout::tabs().panel_view(term.dock_handle(), cx), None);
                    added = true;
                }
                if let Some(tr) = transcript {
                    center = center.child(
                        DockLayout::tabs().panel_view(tr.dock_handle(), cx),
                        Some(px(480.0)),
                    );
                    added = true;
                }
                if !added {
                    let fb =
                        self.ensure_panel_by_key("transcript:main", MAIN_WINDOW_ID, window, cx);
                    center =
                        center.child(DockLayout::tabs().panel_view(fb.dock_handle(), cx), None);
                }

                let mut bottom_tabs = DockLayout::tabs();
                let mut has_bottom = false;
                if let Some(ch) = changes {
                    bottom_tabs = bottom_tabs.panel_view(ch.dock_handle(), cx);
                    has_bottom = true;
                }
                if let Some(ed) = editor {
                    bottom_tabs = bottom_tabs.panel_view(ed.dock_handle(), cx);
                    has_bottom = true;
                }

                dock_area.update(cx, |area, cx| {
                    area.set_center(center, window, cx);
                    Self::configure_optional_dock(
                        area,
                        DockPlacement::Left,
                        sessions.as_ref(),
                        px(230.0),
                        false,
                        window,
                        cx,
                    );
                    area.remove_dock(DockPlacement::Right, window, cx);
                    if has_bottom {
                        area.set_dock(
                            DockPlacement::Bottom,
                            DockLayout::h_split().child(bottom_tabs, None),
                            window,
                            cx,
                        );
                        area.set_dock_size(DockPlacement::Bottom, px(220.0), window, cx);
                        area.set_dock_collapsible(DockPlacement::Bottom, true, window, cx);
                    } else {
                        area.remove_dock(DockPlacement::Bottom, window, cx);
                    }
                });
            }
            WorkspacePreset::Frontend => {
                let mut center = DockLayout::h_split();
                let mut added = false;
                if let Some(ed) = editor {
                    center =
                        center.child(DockLayout::tabs().panel_view(ed.dock_handle(), cx), None);
                    added = true;
                }
                let mut inspect_tabs = DockLayout::tabs();
                let mut has_inspect = false;
                if let Some(ch) = changes {
                    inspect_tabs = inspect_tabs.panel_view(ch.dock_handle(), cx);
                    has_inspect = true;
                }
                if let Some(ctx_p) = context {
                    inspect_tabs = inspect_tabs.panel_view(ctx_p.dock_handle(), cx);
                    has_inspect = true;
                }
                if has_inspect {
                    center = center.child(inspect_tabs, Some(px(460.0)));
                    added = true;
                }
                if !added {
                    let fb =
                        self.ensure_panel_by_key("transcript:main", MAIN_WINDOW_ID, window, cx);
                    center =
                        center.child(DockLayout::tabs().panel_view(fb.dock_handle(), cx), None);
                }

                let mut left_tabs = DockLayout::tabs();
                let mut has_left = false;
                if let Some(tr) = transcript {
                    left_tabs = left_tabs.panel_view(tr.dock_handle(), cx);
                    has_left = true;
                }
                if let Some(sess) = sessions {
                    left_tabs = left_tabs.panel_view(sess.dock_handle(), cx);
                    has_left = true;
                }

                dock_area.update(cx, |area, cx| {
                    area.set_center(center, window, cx);
                    area.remove_dock(DockPlacement::Right, window, cx);
                    if has_left {
                        area.set_dock(
                            DockPlacement::Left,
                            DockLayout::v_split().child(left_tabs, None),
                            window,
                            cx,
                        );
                        area.set_dock_size(DockPlacement::Left, px(390.0), window, cx);
                        area.set_dock_collapsible(DockPlacement::Left, true, window, cx);
                    } else {
                        area.remove_dock(DockPlacement::Left, window, cx);
                    }
                    Self::configure_optional_dock(
                        area,
                        DockPlacement::Bottom,
                        terminal.as_ref(),
                        px(210.0),
                        true,
                        window,
                        cx,
                    );
                });
            }
        }
    }

    fn configure_optional_dock(
        area: &mut DockArea,
        placement: DockPlacement,
        panel: Option<&RegisteredPanel>,
        dock_px: Pixels,
        open: bool,
        window: &mut Window,
        cx: &mut Context<DockArea>,
    ) {
        if let Some(p) = panel {
            let layout = DockLayout::v_split()
                .child(DockLayout::tabs().panel_view(p.dock_handle(), cx), None);
            area.set_dock(placement, layout, window, cx);
            area.set_dock_size(placement, dock_px, window, cx);
            area.set_dock_collapsible(placement, true, window, cx);
            if area.is_dock_open(placement) != open {
                area.toggle_dock(placement, window, cx);
            }
        } else {
            area.remove_dock(placement, window, cx);
        }
    }

    pub fn save_current_main_layout(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let dock_area = self.windows.get(MAIN_WINDOW_ID)?.dock_area.clone();
        let area = dock_area.read(cx);
        let center_tree = area.layout(DockPlacement::Center)?;
        let center = self.capture_pane_node(center_tree.root(), cx)?;

        let mut side_docks = Vec::new();
        for placement in [
            DockPlacement::Left,
            DockPlacement::Bottom,
            DockPlacement::Right,
        ] {
            if let Some(tree) = area.layout(placement)
                && let Some(root) = self.capture_pane_node(tree.root(), cx)
            {
                side_docks.push(SavedSideDock {
                    placement,
                    size: area.dock_size(placement).unwrap_or(px(240.0)),
                    open: area.is_dock_open(placement),
                    root,
                });
            }
        }

        let name = format!("Saved #{}", self.next_saved_number);
        self.next_saved_number += 1;
        self.active_saved_layout = Some(name.clone());
        self.saved_layouts.push(SavedLayoutSnapshot {
            name: name.clone(),
            center,
            side_docks,
        });
        self.store.update(cx, |s, cx| {
            s.set_status_toast(format!("Saved custom workspace snapshot `{name}`"), cx);
        });
        cx.notify();
        Some(name)
    }

    fn capture_pane_node(&self, node: &PaneNode, cx: &App) -> Option<SavedPaneNode> {
        match node.kind() {
            PaneRef::Tabs { panels, active_ix } => {
                let keys: Vec<String> = panels
                    .iter()
                    .filter_map(|pid| self.panels.get(pid).map(|p| p.panel_key(cx)))
                    .collect();
                (!keys.is_empty()).then_some(SavedPaneNode::Tabs {
                    panel_keys: keys,
                    active_ix,
                })
            }
            PaneRef::Split {
                axis,
                children,
                sizes,
            } => {
                let mut out = Vec::new();
                for (ix, child) in children.iter().enumerate() {
                    if let Some(saved) = self.capture_pane_node(child, cx) {
                        out.push((saved, sizes.get(ix).copied().flatten()));
                    }
                }
                (!out.is_empty()).then_some(SavedPaneNode::Split {
                    axis,
                    children: out,
                })
            }
        }
    }

    pub fn restore_saved_layout(
        coordinator: &Entity<Self>,
        name: &str,
        current_window: &mut Window,
        cx: &mut App,
    ) {
        let Some((snapshot, main_handle, main_dock)) = ({
            let wm = coordinator.read(cx);
            let snap = wm.saved_layouts.iter().find(|s| s.name == name).cloned();
            let rec = wm.windows.get(MAIN_WINDOW_ID);
            snap.zip(rec.map(|r| (r.handle, r.dock_area.clone())))
                .map(|(s, (h, d))| (s, h, d))
        }) else {
            return;
        };

        let coord = coordinator.clone();
        let name_owned = name.to_owned();
        with_target_window(main_handle, current_window, cx, |main_win, cx| {
            let (center_opt, built_sides) = coord.update(cx, |wm, cx| {
                wm.active_saved_layout = Some(name_owned.clone());
                let center = wm.materialize_saved_node(&snapshot.center, main_win, cx);
                let mut sides = Vec::new();
                for sd in &snapshot.side_docks {
                    if let Some(layout) = wm.materialize_saved_node(&sd.root, main_win, cx) {
                        sides.push((sd.placement, sd.size, sd.open, layout));
                    }
                }
                (center, sides)
            });

            if let Some(center) = center_opt {
                main_dock.update(cx, |area, cx| {
                    area.set_center(center, main_win, cx);
                    for placement in [
                        DockPlacement::Left,
                        DockPlacement::Bottom,
                        DockPlacement::Right,
                    ] {
                        if !built_sides.iter().any(|(p, ..)| *p == placement) {
                            area.remove_dock(placement, main_win, cx);
                        }
                    }
                    for (placement, dsize, open, layout) in built_sides {
                        area.set_dock(placement, layout, main_win, cx);
                        area.set_dock_size(placement, dsize, main_win, cx);
                        area.set_dock_collapsible(placement, true, main_win, cx);
                        if area.is_dock_open(placement) != open {
                            area.toggle_dock(placement, main_win, cx);
                        }
                    }
                });
            }

            coord.update(cx, |wm, cx| {
                wm.store.update(cx, |s, cx| {
                    s.set_status_toast(format!("Restored saved workspace `{name_owned}`"), cx);
                });
                cx.notify();
            });
        });
    }

    fn materialize_saved_node(
        &mut self,
        saved: &SavedPaneNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<DockLayout> {
        match saved {
            SavedPaneNode::Tabs {
                panel_keys,
                active_ix,
            } => {
                let mut tabs = DockLayout::tabs();
                let mut count = 0usize;
                for key in panel_keys {
                    if self.panel_available_for_main(key, cx) {
                        let p = self.ensure_panel_by_key(key, MAIN_WINDOW_ID, window, cx);
                        tabs = tabs.panel_view(p.dock_handle(), cx);
                        count += 1;
                    }
                }
                (count > 0).then(|| tabs.active_index(*active_ix))
            }
            SavedPaneNode::Split { axis, children } => {
                let mut split = match axis {
                    Axis::Horizontal => DockLayout::h_split(),
                    Axis::Vertical => DockLayout::v_split(),
                };
                let mut count = 0usize;
                for (child_node, sz) in children {
                    if let Some(child_layout) = self.materialize_saved_node(child_node, window, cx)
                    {
                        split = split.child(child_layout, *sz);
                        count += 1;
                    }
                }
                (count > 0).then_some(split)
            }
        }
    }

    pub fn toggle_window_session_pin(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let active_sid = self.store.read(cx).active_session_id().to_owned();
        if let Some(rec) = self.windows.get_mut(window_id) {
            rec.follow_active_session = !rec.follow_active_session;
            if !rec.follow_active_session {
                rec.pinned_session_id.clone_from(&active_sid);
            }
            let mode_str = if rec.follow_active_session {
                "🔗 Following MAIN session".to_owned()
            } else {
                format!("📌 Pinned to `{}`", rec.pinned_session_id)
            };
            self.store.update(cx, |s, cx| {
                s.set_status_toast(format!("Window `{window_id}`: {mode_str}"), cx);
            });
            cx.notify();
        }
    }

    pub fn cycle_window_pinned_session(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let sessions: Vec<String> = self
            .store
            .read(cx)
            .sessions()
            .iter()
            .map(|s| s.session_id.clone())
            .collect();
        if sessions.is_empty() {
            return;
        }
        let active_sid = self.store.read(cx).active_session_id().to_owned();
        if let Some(rec) = self.windows.get_mut(window_id) {
            let cur = if rec.follow_active_session || rec.pinned_session_id.is_empty() {
                &active_sid
            } else {
                &rec.pinned_session_id
            };
            let next_ix = sessions
                .iter()
                .position(|id| id == cur)
                .map_or(0, |ix| (ix + 1) % sessions.len());
            let next_sid = sessions[next_ix].clone();
            rec.follow_active_session = false;
            rec.pinned_session_id.clone_from(&next_sid);
            self.store.update(cx, |s, cx| {
                s.set_status_toast(format!("Pinned `{window_id}` to session `{next_sid}`"), cx);
            });
            cx.notify();
        }
    }

    pub fn set_window_pinned_session(
        &mut self,
        window_id: &str,
        session_id: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let sid = session_id.into();
        if let Some(rec) = self.windows.get_mut(window_id) {
            rec.follow_active_session = false;
            rec.pinned_session_id.clone_from(&sid);
            cx.notify();
        }
    }

    pub fn toggle_self_drawn_controls(&mut self, window_id: &str, cx: &mut Context<Self>) {
        if let Some(rec) = self.windows.get_mut(window_id) {
            rec.self_drawn_controls = !rec.self_drawn_controls;
            cx.notify();
        }
    }

    pub fn toggle_lifecycle_inspector(&mut self, window_id: &str, cx: &mut Context<Self>) {
        if let Some(rec) = self.windows.get_mut(window_id) {
            rec.inspector_open = !rec.inspector_open;
            cx.notify();
        }
    }

    pub fn set_close_policy(&mut self, policy: MainClosePolicy, cx: &mut Context<Self>) {
        self.close_policy = policy;
        self.store.update(cx, |s, cx| {
            s.set_status_toast(format!("Main close policy: {}", policy.label()), cx);
        });
        cx.notify();
    }

    pub fn toggle_close_policy(&mut self, cx: &mut Context<Self>) {
        let next = match self.close_policy {
            MainClosePolicy::CascadeQuit => MainClosePolicy::KeepPopoutsAlive,
            MainClosePolicy::KeepPopoutsAlive => MainClosePolicy::CascadeQuit,
        };
        self.set_close_policy(next, cx);
    }

    fn install_os_close_hook(
        coordinator: &Entity<Self>,
        window_id: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        let coord = coordinator.clone();
        window.on_window_should_close(cx, move |win, cx| {
            if coord.read(cx).suppress_close_hook {
                return true;
            }
            Self::handle_close_lifecycle(&coord, &window_id, win, cx)
        });
    }

    pub fn request_close_window(
        coordinator: &Entity<Self>,
        window_id: &str,
        current_window: &mut Window,
        cx: &mut App,
    ) {
        let Some(target_handle) = coordinator
            .read(cx)
            .windows
            .get(window_id)
            .map(|r| r.handle)
        else {
            return;
        };

        if window_id != MAIN_WINDOW_ID {
            let (panels_to_redock, pop_dock, main_target) = {
                let wm = coordinator.read(cx);
                let pop_dock = wm.windows.get(window_id).map(|r| r.dock_area.clone());
                let panels = pop_dock
                    .as_ref()
                    .map(|d| collect_dock_panel_ids(d.read(cx)))
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|pid| wm.panels.get(&pid).cloned())
                    .collect::<Vec<_>>();
                let main = wm
                    .windows
                    .get(MAIN_WINDOW_ID)
                    .map(|m| (m.handle, m.dock_area.clone()));
                (panels, pop_dock, main)
            };

            let coord = coordinator.clone();
            with_target_window(target_handle, current_window, cx, |target_win, cx| {
                if let Some(dock) = &pop_dock {
                    dock.update(cx, |area, cx| {
                        for p in &panels_to_redock {
                            p.remove_from_dock(area, target_win, cx);
                        }
                    });
                }
                coord.update(cx, |wm, _| wm.suppress_close_hook = true);
                target_win.remove_window();
                coord.update(cx, |wm, _| wm.suppress_close_hook = false);
            });

            let wid_owned = window_id.to_owned();
            if let Some((main_handle, main_dock)) = main_target {
                for p in &panels_to_redock {
                    p.set_window_id(MAIN_WINDOW_ID, cx);
                }
                let redocked_count = panels_to_redock.len();
                with_target_window(main_handle, current_window, cx, |main_win, cx| {
                    main_dock.update(cx, |area, cx| {
                        for p in &panels_to_redock {
                            area.add_panel_view(
                                p.dock_handle(),
                                DockPlacement::Center,
                                None,
                                main_win,
                                cx,
                            );
                        }
                    });
                });
                coordinator.update(cx, |wm, cx| {
                    wm.windows.remove(&wid_owned);
                    wm.store.update(cx, |s, cx| {
                        s.set_status_toast(
                            format!(
                                "Closed `{wid_owned}` · Auto-redocked {redocked_count} panel(s) into MAIN"
                            ),
                            cx,
                        );
                    });
                    cx.notify();
                });
            } else {
                coordinator.update(cx, |wm, cx| {
                    wm.windows.remove(&wid_owned);
                    if wm.windows.is_empty() {
                        wm.store.update(cx, |s, _| s.shutdown_background_streams());
                    }
                    cx.notify();
                });
            }
            return;
        }

        let coord = coordinator.clone();
        let wid = window_id.to_owned();
        with_target_window(target_handle, current_window, cx, |target_win, cx| {
            if Self::handle_close_lifecycle(&coord, &wid, target_win, cx) {
                coord.update(cx, |wm, _| wm.suppress_close_hook = true);
                target_win.remove_window();
                coord.update(cx, |wm, _| wm.suppress_close_hook = false);
            }
        });
    }

    fn handle_close_lifecycle(
        coordinator: &Entity<Self>,
        window_id: &str,
        closing_window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if !coordinator.read(cx).windows.contains_key(window_id) {
            return true;
        }

        if window_id != MAIN_WINDOW_ID {
            let (panels_to_redock, main_target) = {
                let wm = coordinator.read(cx);
                let panels = wm
                    .windows
                    .get(window_id)
                    .map(|rec| collect_dock_panel_ids(rec.dock_area.read(cx)))
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|pid| wm.panels.get(&pid).cloned())
                    .collect::<Vec<_>>();
                let main = wm
                    .windows
                    .get(MAIN_WINDOW_ID)
                    .map(|m| (m.handle, m.dock_area.clone()));
                (panels, main)
            };

            if let Some(pop_dock) = coordinator
                .read(cx)
                .windows
                .get(window_id)
                .map(|r| r.dock_area.clone())
            {
                pop_dock.update(cx, |area, cx| {
                    for p in &panels_to_redock {
                        p.remove_from_dock(area, closing_window, cx);
                    }
                });
            }

            if let Some((main_handle, main_dock)) = main_target {
                for p in &panels_to_redock {
                    p.set_window_id(MAIN_WINDOW_ID, cx);
                }
                let redocked_count = panels_to_redock.len();
                let _ = main_handle.update(cx, |_, main_win, cx| {
                    main_dock.update(cx, |area, cx| {
                        for p in &panels_to_redock {
                            area.add_panel_view(
                                p.dock_handle(),
                                DockPlacement::Center,
                                None,
                                main_win,
                                cx,
                            );
                        }
                    });
                });
                let wid_owned = window_id.to_owned();
                coordinator.update(cx, |wm, cx| {
                    wm.windows.remove(&wid_owned);
                    wm.store.update(cx, |s, cx| {
                        s.set_status_toast(
                            format!(
                                "Closed `{wid_owned}` · Auto-redocked {redocked_count} panel(s) into MAIN"
                            ),
                            cx,
                        );
                    });
                    cx.notify();
                });
            } else {
                let wid_owned = window_id.to_owned();
                coordinator.update(cx, |wm, cx| {
                    wm.windows.remove(&wid_owned);
                    if wm.windows.is_empty() {
                        wm.store.update(cx, |s, _| s.shutdown_background_streams());
                    }
                    cx.notify();
                });
            }
            return true;
        }

        let (policy, secondary_handles) = {
            let wm = coordinator.read(cx);
            let handles: Vec<(String, AnyWindowHandle)> = wm
                .windows
                .values()
                .filter(|w| w.window_id != MAIN_WINDOW_ID)
                .map(|w| (w.window_id.clone(), w.handle))
                .collect();
            (wm.close_policy, handles)
        };

        if policy == MainClosePolicy::KeepPopoutsAlive && !secondary_handles.is_empty() {
            coordinator.update(cx, |wm, cx| {
                wm.windows.remove(MAIN_WINDOW_ID);
                wm.store.update(cx, |s, cx| {
                    s.set_status_toast(
                        "MAIN closed (KeepPopoutsAlive) · Click `⌂ Reopen Main` in any pop-out to restore",
                        cx,
                    );
                });
                cx.notify();
            });
            return true;
        }

        coordinator.update(cx, |wm, cx| {
            wm.suppress_close_hook = true;
            wm.windows.clear();
            wm.store.update(cx, |s, _| s.shutdown_background_streams());
            cx.notify();
        });
        for (_, handle) in secondary_handles {
            let _ = handle.update(cx, |_, sec_win, _| sec_win.remove_window());
        }
        coordinator.update(cx, |wm, _| wm.suppress_close_hook = false);
        true
    }

    fn close_secondary_window_handle(
        coordinator: &Entity<Self>,
        window_id: &str,
        handle: AnyWindowHandle,
        cx: &mut App,
    ) {
        let wid = window_id.to_owned();
        coordinator.update(cx, |wm, cx| {
            wm.windows.remove(&wid);
            cx.notify();
        });
        let coord = coordinator.clone();
        cx.defer(move |cx| {
            coord.update(cx, |wm, _| wm.suppress_close_hook = true);
            let _ = handle.update(cx, |_, win, _| win.remove_window());
            coord.update(cx, |wm, _| wm.suppress_close_hook = false);
        });
    }
}

pub fn collect_dock_panel_ids(area: &DockArea) -> Vec<PanelId> {
    let mut ids = Vec::new();
    for placement in [
        DockPlacement::Left,
        DockPlacement::Center,
        DockPlacement::Right,
        DockPlacement::Bottom,
    ] {
        if let Some(tree) = area.layout(placement) {
            tree.root().walk(&mut |node| {
                if let PaneRef::Tabs { panels, .. } = node.kind() {
                    for &pid in panels {
                        if !ids.contains(&pid) {
                            ids.push(pid);
                        }
                    }
                }
            });
        }
    }
    ids
}

fn with_target_window<R>(
    target_handle: AnyWindowHandle,
    current_window: &mut Window,
    cx: &mut App,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> Option<R> {
    if target_handle == current_window.window_handle() {
        Some(f(current_window, cx))
    } else {
        target_handle
            .update(cx, |_, target_win, cx| f(target_win, cx))
            .ok()
    }
}

fn role_number(role: WindowRole) -> u32 {
    match role {
        WindowRole::Main => 0,
        WindowRole::Popout { number } => number,
    }
}
