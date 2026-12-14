//! Multi-tab, multi-pane GPUI workspace backed by `term::TabManager` + `term::PaneTree`,
//! with CWD inheritance on new splits/tabs, proportional split weights, live `viminal.toml`
//! hot-reload, dynamic font zoom, and `:save-session` / `:load-session` persistence.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use gpui::{
    AnimationExt, AnyElement, Context, Entity, MouseButton, Render, SpringAnimation, SpringConfig,
    Subscription, Window, div, prelude::*, px,
};
use term::{
    Config, LayoutNode, Palette, PaneId, SavedLayoutNode, SavedSplitAxis, SavedTab, SplitAxis,
    TabId, TabLayout, TabManager, WorkspaceSnapshot,
};

use crate::terminal_view::{AppOptions, PaneAction, TerminalView};
use crate::theme::UiTheme;

/// Critically-damped spring for smooth, snappy chrome transitions (Sidebar width / Topbar height).
const CHROME_SPRING: SpringConfig = SpringConfig::new(420.0, 36.0, 1.0);

pub struct WorkspaceView {
    tabs: TabManager,
    panes: HashMap<PaneId, Entity<TerminalView>>,
    _subs: HashMap<PaneId, Subscription>,
    next_pane_id: u64,
    next_tab_id: u64,
    config: Config,
    active_palette: Palette,
    tab_layout: TabLayout,
    sidebar_collapsed: bool,
    base_font_size: f32,
    options: AppOptions,
    _config_watch_task: gpui::Task<()>,
}

impl WorkspaceView {
    pub fn new(
        config: Config,
        options: AppOptions,
        initial_toast: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let first_tab = TabId(1);
        let first_pane = PaneId(1);
        let base_font_size = config.font.size;
        let config_path = Config::config_path();
        let initial_mtime = config_path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok()?.modified().ok());

        let config_watch_task = cx.spawn(async move |this, cx| {
            let mut last_mtime: Option<SystemTime> = initial_mtime;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let Some(ref path) = config_path else {
                    continue;
                };
                let cur_mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
                if cur_mtime != last_mtime {
                    last_mtime = cur_mtime;
                    let (new_cfg, err) = Config::load_or_default();
                    let alive = this
                        .update(cx, |ws, cx| {
                            if let Some(msg) = err {
                                ws.show_toast_on_focused(format!("Config error: {msg}"), cx);
                            } else {
                                ws.apply_reloaded_config(new_cfg, cx);
                            }
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
            }
        });

        let theme_name = options.theme_override.as_deref().unwrap_or(&config.theme);
        let active_palette = Palette::by_name(theme_name).unwrap_or_default();
        let tab_layout = config.ui.tab_layout;

        let mut ws = Self {
            tabs: TabManager::new(first_tab, first_pane, "viminal"),
            panes: HashMap::new(),
            _subs: HashMap::new(),
            next_pane_id: 2,
            next_tab_id: 2,
            config,
            active_palette,
            tab_layout,
            sidebar_collapsed: false,
            base_font_size,
            options: options.clone(),
            _config_watch_task: config_watch_task,
        };

        if let Some(ref session_name) = options.session_name {
            match WorkspaceSnapshot::load(session_name) {
                Ok(snapshot) => {
                    ws.restore_snapshot(snapshot, cx);
                    ws.show_toast_on_focused(format!("Loaded session '{session_name}'"), cx);
                    let focused = ws.tabs.active_tab().tree.focused();
                    ws.focus_pane(focused, window, cx);
                    return ws;
                }
                Err(err) => {
                    ws.spawn_pane_entity(
                        first_pane,
                        None,
                        Some(format!("Session '{session_name}': {err}")),
                        cx,
                    );
                    ws.focus_pane(first_pane, window, cx);
                    return ws;
                }
            }
        }

        ws.spawn_pane_entity(first_pane, None, initial_toast, cx);
        ws.focus_pane(first_pane, window, cx);
        ws
    }

    fn spawn_pane_entity(
        &mut self,
        id: PaneId,
        cwd: Option<PathBuf>,
        toast: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let cfg = self.config.clone();
        let opts = self.options.clone();
        let pane = cx.new(|cx| TerminalView::new(id, cfg, opts, cwd, toast, cx));
        let sub = cx.subscribe(&pane, |this, _pane, action: &PaneAction, cx| {
            this.handle_action(action.clone(), cx);
        });
        self.panes.insert(id, pane);
        self._subs.insert(id, sub);
    }

    fn active_pane_cwd(&self, cx: &Context<Self>) -> Option<PathBuf> {
        let id = self.tabs.active_tab().tree.focused();
        self.panes.get(&id)?.read(cx).current_cwd()
    }

    fn apply_reloaded_config(&mut self, new_cfg: Config, cx: &mut Context<Self>) {
        self.base_font_size = new_cfg.font.size;
        if let Some(pal) = Palette::by_name(&new_cfg.theme) {
            self.active_palette = pal;
        }
        self.tab_layout = new_cfg.ui.tab_layout;
        self.config = new_cfg.clone();
        for pane in self.panes.values() {
            pane.update(cx, |v, cx| v.apply_config(new_cfg.clone(), cx));
        }
        cx.notify();
    }

    fn show_toast_on_focused(&self, msg: String, cx: &mut Context<Self>) {
        let id = self.tabs.active_tab().tree.focused();
        if let Some(pane) = self.panes.get(&id) {
            pane.update(cx, |v, cx| v.set_status_message(msg, cx));
        }
    }

    fn capture_snapshot(&self, cx: &Context<Self>) -> WorkspaceSnapshot {
        let tabs = self
            .tabs
            .tabs()
            .iter()
            .map(|tab| {
                let focused = tab.tree.focused();
                SavedTab {
                    title: tab.title.clone(),
                    layout: self.capture_node(tab.tree.root(), focused, cx),
                }
            })
            .collect();
        WorkspaceSnapshot {
            version: 1,
            active_tab: self.tabs.active_index(),
            tabs,
        }
    }

    fn capture_node(
        &self,
        node: &LayoutNode,
        focused: PaneId,
        cx: &Context<Self>,
    ) -> SavedLayoutNode {
        match node {
            LayoutNode::Leaf(id) => {
                let cwd = self
                    .panes
                    .get(id)
                    .and_then(|p| p.read(cx).current_cwd())
                    .map(|p| p.display().to_string());
                SavedLayoutNode::Pane {
                    cwd,
                    focused: *id == focused,
                }
            }
            LayoutNode::Split { axis, children } => SavedLayoutNode::Split {
                axis: match axis {
                    SplitAxis::Horizontal => SavedSplitAxis::Horizontal,
                    SplitAxis::Vertical => SavedSplitAxis::Vertical,
                },
                children: children
                    .iter()
                    .map(|(w, c)| (*w, self.capture_node(c, focused, cx)))
                    .collect(),
            },
        }
    }

    fn restore_snapshot(&mut self, snapshot: WorkspaceSnapshot, cx: &mut Context<Self>) {
        if snapshot.tabs.is_empty() {
            return;
        }
        self.panes.clear();
        self._subs.clear();

        let mut built_tabs = Vec::with_capacity(snapshot.tabs.len());
        for saved_tab in &snapshot.tabs {
            let tab_id = TabId(self.next_tab_id);
            self.next_tab_id += 1;
            let first_pane = PaneId(self.next_pane_id);
            self.next_pane_id += 1;
            let mut tree = term::PaneTree::new(first_pane);
            let mut focused_pane = first_pane;
            let mut pane_specs: Vec<(PaneId, Option<PathBuf>)> = Vec::new();
            self.hydrate_saved_node(
                &saved_tab.layout,
                first_pane,
                &mut tree,
                &mut focused_pane,
                &mut pane_specs,
            );
            tree.set_focused(focused_pane);
            for (pid, cwd) in pane_specs {
                self.spawn_pane_entity(pid, cwd, None, cx);
            }
            built_tabs.push((tab_id, saved_tab.title.clone(), tree));
        }

        let mut iter = built_tabs.into_iter();
        let (first_tid, first_title, first_tree) = iter.next().unwrap();
        let first_pid = first_tree.focused();
        let mut mgr = TabManager::new(first_tid, first_pid, first_title);
        mgr.active_tab_mut().tree = first_tree;

        for (tid, title, tree) in iter {
            let pid = tree.focused();
            mgr.new_tab(tid, pid, title);
            mgr.active_tab_mut().tree = tree;
        }
        let target_idx = snapshot.active_tab.min(mgr.len().saturating_sub(1));
        mgr.select_index(target_idx);

        self.tabs = mgr;
        self.sync_focus_flags(cx);
        cx.notify();
    }

    fn hydrate_saved_node(
        &mut self,
        node: &SavedLayoutNode,
        slot: PaneId,
        tree: &mut term::PaneTree,
        focused_out: &mut PaneId,
        specs: &mut Vec<(PaneId, Option<PathBuf>)>,
    ) {
        match node {
            SavedLayoutNode::Pane { cwd, focused } => {
                if *focused {
                    *focused_out = slot;
                }
                specs.push((slot, cwd.as_deref().map(PathBuf::from)));
            }
            SavedLayoutNode::Split { axis, children } => {
                if children.is_empty() {
                    specs.push((slot, None));
                    return;
                }
                let split_axis = match axis {
                    SavedSplitAxis::Horizontal => SplitAxis::Horizontal,
                    SavedSplitAxis::Vertical => SplitAxis::Vertical,
                };
                let mut child_slots = vec![slot];
                for _ in 1..children.len() {
                    let new_pid = PaneId(self.next_pane_id);
                    self.next_pane_id += 1;
                    let anchor = *child_slots.last().unwrap();
                    tree.split(anchor, split_axis, new_pid);
                    child_slots.push(new_pid);
                }
                for ((_, child_node), child_slot) in children.iter().zip(child_slots) {
                    self.hydrate_saved_node(child_node, child_slot, tree, focused_out, specs);
                }
            }
        }
    }

    fn handle_action(&mut self, action: PaneAction, cx: &mut Context<Self>) {
        match action {
            PaneAction::FocusSelf(id) => {
                if self.tabs.active_tab_mut().tree.set_focused(id) {
                    self.sync_focus_flags(cx);
                    cx.notify();
                }
            }
            PaneAction::TitleChanged { pane, title } => {
                let tab_id = self
                    .tabs
                    .tabs()
                    .iter()
                    .find(|t| t.tree.focused() == pane)
                    .map(|t| t.id);
                if let Some(tid) = tab_id {
                    self.tabs.set_title(tid, title);
                    cx.notify();
                }
            }
            PaneAction::Split { pane, axis } => {
                let cwd = self.panes.get(&pane).and_then(|p| p.read(cx).current_cwd());
                let new_id = PaneId(self.next_pane_id);
                self.next_pane_id += 1;
                if self.tabs.active_tab_mut().tree.split(pane, axis, new_id) {
                    self.spawn_pane_entity(new_id, cwd, None, cx);
                    self.sync_focus_flags(cx);
                    cx.notify();
                }
            }
            PaneAction::FocusDir(dir) => {
                if self
                    .tabs
                    .active_tab_mut()
                    .tree
                    .focus_direction(dir)
                    .is_some()
                {
                    self.sync_focus_flags(cx);
                    cx.notify();
                }
            }
            PaneAction::Close(id) => {
                self.panes.remove(&id);
                self._subs.remove(&id);
                if self.tabs.active_tab_mut().tree.close(id).is_some() {
                    self.sync_focus_flags(cx);
                    cx.notify();
                } else {
                    let active_tab_id = self.tabs.active_tab().id;
                    if self.tabs.close_tab(active_tab_id).is_some() {
                        self.sync_focus_flags(cx);
                        cx.notify();
                    } else {
                        cx.quit();
                    }
                }
            }
            PaneAction::ToggleZoom => {
                self.tabs.active_tab_mut().tree.toggle_zoom();
                self.sync_focus_flags(cx);
                cx.notify();
            }
            PaneAction::Equalize => {
                self.tabs.active_tab_mut().tree.equalize();
                cx.notify();
            }
            PaneAction::ResizeFocused(delta) => {
                if self.tabs.active_tab_mut().tree.resize_focused(delta) {
                    cx.notify();
                }
            }
            PaneAction::SetTheme(name) => {
                if let Some(palette) = Palette::by_name(&name) {
                    self.config.theme = name.clone();
                    self.active_palette = palette.clone();
                    for pane in self.panes.values() {
                        pane.update(cx, |v, cx| v.apply_palette(palette.clone(), &name, cx));
                    }
                    cx.notify();
                } else {
                    let available = Palette::theme_names().join(", ");
                    self.show_toast_on_focused(
                        format!("Unknown theme '{name}' (try: {available})"),
                        cx,
                    );
                }
            }
            PaneAction::FontSizeDelta(delta) => {
                let next = (self.config.font.size + delta).clamp(8.0, 48.0);
                self.config.font.size = next;
                for pane in self.panes.values() {
                    pane.update(cx, |v, cx| v.set_font_size(next, cx));
                }
            }
            PaneAction::FontSizeReset => {
                let base = self.base_font_size;
                self.config.font.size = base;
                for pane in self.panes.values() {
                    pane.update(cx, |v, cx| v.set_font_size(base, cx));
                }
            }
            PaneAction::SaveSession(name) => {
                let snap = self.capture_snapshot(cx);
                let n_tabs = snap.tabs.len();
                let n_panes = self.panes.len();
                match snap.save(&name) {
                    Ok(_) => self.show_toast_on_focused(
                        format!("Saved session '{name}' ({n_tabs} tabs, {n_panes} panes)"),
                        cx,
                    ),
                    Err(err) => {
                        self.show_toast_on_focused(format!("Save session failed: {err}"), cx)
                    }
                }
            }
            PaneAction::LoadSession(name) => match WorkspaceSnapshot::load(&name) {
                Ok(snap) => {
                    self.restore_snapshot(snap, cx);
                    self.show_toast_on_focused(format!("Loaded session '{name}'"), cx);
                }
                Err(err) => {
                    self.show_toast_on_focused(format!("Load session failed: {err}"), cx);
                }
            },
            PaneAction::TabNew => {
                let cwd = self.active_pane_cwd(cx);
                let tab_id = TabId(self.next_tab_id);
                self.next_tab_id += 1;
                let pane_id = PaneId(self.next_pane_id);
                self.next_pane_id += 1;
                let title = cwd
                    .as_ref()
                    .and_then(|p| p.file_name().and_then(|n| n.to_str()))
                    .unwrap_or("shell")
                    .to_string();
                self.tabs.new_tab(tab_id, pane_id, title);
                self.spawn_pane_entity(pane_id, cwd, None, cx);
                self.sync_focus_flags(cx);
                cx.notify();
            }
            PaneAction::TabNext => {
                self.tabs.next_tab();
                self.sync_focus_flags(cx);
                cx.notify();
            }
            PaneAction::TabPrev => {
                self.tabs.prev_tab();
                self.sync_focus_flags(cx);
                cx.notify();
            }
            PaneAction::TabClose => {
                let tab_id = self.tabs.active_tab().id;
                self.close_tab_by_id(tab_id, cx);
            }
            PaneAction::TabCloseIndex(idx) => {
                if let Some(tab_id) = self.tabs.tabs().get(idx).map(|t| t.id) {
                    self.close_tab_by_id(tab_id, cx);
                }
            }
            PaneAction::TabSelect(idx) => {
                if self.tabs.select_index(idx) {
                    self.sync_focus_flags(cx);
                    cx.notify();
                }
            }
            PaneAction::ToggleTabLayout => {
                self.tab_layout = match self.tab_layout {
                    TabLayout::Sidebar => TabLayout::Topbar,
                    TabLayout::Topbar => TabLayout::Sidebar,
                };
                self.sidebar_collapsed = false;
                cx.notify();
            }
            PaneAction::SetTabLayout(layout) => {
                self.tab_layout = layout;
                self.sidebar_collapsed = false;
                cx.notify();
            }
            PaneAction::ToggleSidebarCollapsed => {
                if self.tab_layout == TabLayout::Sidebar {
                    self.sidebar_collapsed = !self.sidebar_collapsed;
                    cx.notify();
                }
            }
        }
    }

    fn close_tab_by_id(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let pane_ids = self
            .tabs
            .tabs()
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.tree.pane_ids())
            .unwrap_or_default();
        for pid in pane_ids {
            self.panes.remove(&pid);
            self._subs.remove(&pid);
        }
        if self.tabs.close_tab(tab_id).is_some() {
            self.sync_focus_flags(cx);
            cx.notify();
        } else {
            cx.quit();
        }
    }

    fn focus_pane(&self, id: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = self.panes.get(&id) {
            let fh = pane.read(cx).focus_handle().clone();
            window.focus(&fh, cx);
        }
    }

    fn sync_focus_flags(&self, cx: &mut Context<Self>) {
        let active_tab = self.tabs.active_tab();
        let focused = active_tab.tree.focused();
        let zoomed = active_tab.tree.zoomed();
        for (&id, pane) in &self.panes {
            pane.update(cx, |view, cx| {
                view.set_pane_focused(id == focused, cx);
                view.set_zoomed(zoomed == Some(id));
            });
        }
    }

    fn render_node(
        &self,
        node: &LayoutNode,
        weight: f32,
        focused: PaneId,
        multi: bool,
        theme: &UiTheme,
    ) -> AnyElement {
        match node {
            LayoutNode::Leaf(id) => {
                let is_focused = *id == focused;
                let border_color = if multi && is_focused {
                    theme.border_focus
                } else {
                    theme.border
                };
                let mut container = div()
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .rounded(px(10.0))
                    .bg(theme.surface)
                    .border_1()
                    .border_color(border_color)
                    .overflow_hidden();
                container.style().flex_grow = Some(weight.max(0.05));
                container.style().flex_shrink = Some(1.0);
                container.style().flex_basis = Some(px(0.0).into());
                if let Some(pane) = self.panes.get(id) {
                    container = container.child(pane.clone());
                }
                container.into_any_element()
            }
            LayoutNode::Split { axis, children } => {
                let mut container = match axis {
                    SplitAxis::Vertical => div().flex().flex_row(),
                    SplitAxis::Horizontal => div().flex().flex_col(),
                }
                .gap(px(6.0))
                .min_w_0()
                .min_h_0()
                .size_full()
                .overflow_hidden();
                container.style().flex_grow = Some(weight.max(0.05));
                container.style().flex_shrink = Some(1.0);
                container.style().flex_basis = Some(px(0.0).into());

                for (child_weight, child) in children {
                    container = container.child(self.render_node(
                        child,
                        *child_weight,
                        focused,
                        multi,
                        theme,
                    ));
                }
                container.into_any_element()
            }
        }
    }

    fn tab_subtitle(&self, tab: &term::Tab, cx: &Context<Self>) -> String {
        let pane_count = tab.tree.len();
        let focused = tab.tree.focused();
        let base = self
            .panes
            .get(&focused)
            .map(|p| p.read(cx).sidebar_subtitle())
            .unwrap_or_else(|| "shell".into());
        if pane_count > 1 {
            format!("{pane_count} panes · {base}")
        } else {
            base
        }
    }

    fn render_topbar(&self, theme: &UiTheme, visible: bool, cx: &mut Context<Self>) -> AnyElement {
        let active_idx = self.tabs.active_index();
        let multi_tabs = self.tabs.len() > 1;
        let tab_items: Vec<_> = self
            .tabs
            .tabs()
            .iter()
            .enumerate()
            .map(|(idx, tab)| {
                let is_active = idx == active_idx;
                let pane_count = tab.tree.len();
                let title = if pane_count > 1 {
                    format!("{} ({pane_count})", tab.title)
                } else {
                    tab.title.clone()
                };
                div()
                    .h(px(28.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .cursor_pointer()
                    .border_1()
                    .bg(if is_active {
                        theme.surface_elev
                    } else {
                        theme.chassis
                    })
                    .border_color(if is_active {
                        theme.border_strong
                    } else {
                        theme.chassis
                    })
                    .text_color(if is_active { theme.fg } else { theme.fg_muted })
                    .hover(|s| {
                        s.bg(if is_active {
                            theme.surface_elev
                        } else {
                            theme.surface_hover
                        })
                        .text_color(theme.fg)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |ws, _, _, cx| {
                            ws.handle_action(PaneAction::TabSelect(idx), cx);
                        }),
                    )
                    .child(
                        div()
                            .text_color(if is_active {
                                theme.accent
                            } else {
                                theme.fg_dim
                            })
                            .child(format!("{}", idx + 1)),
                    )
                    .child(
                        div()
                            .when(is_active, |el| el.font_weight(gpui::FontWeight::MEDIUM))
                            .child(title),
                    )
                    .when(multi_tabs && is_active, |el| {
                        el.child(
                            div()
                                .px(px(3.0))
                                .rounded(px(4.0))
                                .text_color(theme.fg_dim)
                                .hover(|s| s.bg(theme.surface_hover).text_color(theme.fg))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |ws, _, _, cx| {
                                        cx.stop_propagation();
                                        ws.handle_action(PaneAction::TabCloseIndex(idx), cx);
                                    }),
                                )
                                .child("×"),
                        )
                    })
            })
            .collect();

        let focused_pane = self.tabs.active_tab().tree.focused();
        let target_h = if visible { 42.0 } else { 0.0 };

        div()
            .flex_none()
            .w_full()
            .overflow_hidden()
            .bg(theme.chassis)
            .child(
                div()
                    .h(px(42.0))
                    .px(px(10.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .mr_2()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.fg)
                                    .child("Viminal"),
                            )
                            .children(tab_items)
                            .child(
                                div()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .text_color(theme.fg_muted)
                                    .hover(|s| s.bg(theme.surface_hover).text_color(theme.fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|ws, _, _, cx| {
                                            ws.handle_action(PaneAction::TabNew, cx);
                                        }),
                                    )
                                    .child("+"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .h(px(26.0))
                                    .px(px(8.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .text_color(theme.fg_muted)
                                    .hover(|s| s.bg(theme.surface_hover).text_color(theme.fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|ws, _, _, cx| {
                                            ws.handle_action(PaneAction::ToggleTabLayout, cx);
                                        }),
                                    )
                                    .child("Sidebar"),
                            )
                            .child(
                                div()
                                    .h(px(26.0))
                                    .px(px(8.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .text_color(theme.fg_muted)
                                    .hover(|s| s.bg(theme.surface_hover).text_color(theme.fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |ws, _, _, cx| {
                                            ws.handle_action(
                                                PaneAction::Split {
                                                    pane: focused_pane,
                                                    axis: SplitAxis::Vertical,
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                                    .child("Split"),
                            ),
                    ),
            )
            .with_spring(
                "viminal-topbar-h",
                SpringAnimation::new(CHROME_SPRING).to(target_h),
                |el, h| el.h(px(h.max(0.0))),
            )
            .into_any_element()
    }

    fn render_sidebar(&self, theme: &UiTheme, visible: bool, cx: &mut Context<Self>) -> AnyElement {
        let active_idx = self.tabs.active_index();
        let multi_tabs = self.tabs.len() > 1;
        let full_w = self.config.ui.sidebar_width.clamp(140.0, 320.0);
        let target_w = if visible { full_w } else { 0.0 };

        let tab_rows: Vec<_> = self
            .tabs
            .tabs()
            .iter()
            .enumerate()
            .map(|(idx, tab)| {
                let is_active = idx == active_idx;
                let subtitle = self.tab_subtitle(tab, cx);
                div()
                    .w_full()
                    .px(px(9.0))
                    .py(px(7.0))
                    .rounded(px(9.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .cursor_pointer()
                    .border_1()
                    .bg(if is_active {
                        theme.surface_elev
                    } else {
                        theme.chassis
                    })
                    .border_color(if is_active {
                        theme.border_strong
                    } else {
                        theme.chassis
                    })
                    .hover(|s| {
                        s.bg(if is_active {
                            theme.surface_elev
                        } else {
                            theme.surface_hover
                        })
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |ws, _, _, cx| {
                            ws.handle_action(PaneAction::TabSelect(idx), cx);
                        }),
                    )
                    .child(
                        div()
                            .w(px(14.0))
                            .flex_none()
                            .text_xs()
                            .text_color(if is_active {
                                theme.accent
                            } else {
                                theme.fg_dim
                            })
                            .child(format!("{}", idx + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(if is_active {
                                        gpui::FontWeight::SEMIBOLD
                                    } else {
                                        gpui::FontWeight::MEDIUM
                                    })
                                    .text_color(if is_active { theme.fg } else { theme.fg_muted })
                                    .child(tab.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(if is_active {
                                        theme.fg_muted
                                    } else {
                                        theme.fg_dim
                                    })
                                    .child(subtitle),
                            ),
                    )
                    .when(multi_tabs && is_active, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .px(px(4.0))
                                .rounded(px(5.0))
                                .text_xs()
                                .text_color(theme.fg_dim)
                                .hover(|s| s.bg(theme.surface_hover).text_color(theme.fg))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |ws, _, _, cx| {
                                        cx.stop_propagation();
                                        ws.handle_action(PaneAction::TabCloseIndex(idx), cx);
                                    }),
                                )
                                .child("×"),
                        )
                    })
            })
            .collect();

        let focused_pane = self.tabs.active_tab().tree.focused();

        div()
            .flex_none()
            .h_full()
            .overflow_hidden()
            .bg(theme.chassis)
            .child(
                div()
                    .w(px(full_w))
                    .h_full()
                    .flex()
                    .flex_col()
                    .pt(px(10.0))
                    .pb(px(8.0))
                    .pl(px(10.0))
                    .pr(px(6.0))
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(4.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.fg)
                                    .child("Viminal"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .cursor_pointer()
                                            .text_size(px(10.5))
                                            .text_color(theme.fg_muted)
                                            .hover(|s| {
                                                s.bg(theme.surface_hover).text_color(theme.fg)
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|ws, _, _, cx| {
                                                    ws.handle_action(
                                                        PaneAction::ToggleTabLayout,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child("Top"),
                                    )
                                    .child(
                                        div()
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(theme.fg_muted)
                                            .hover(|s| {
                                                s.bg(theme.surface_hover).text_color(theme.fg)
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|ws, _, _, cx| {
                                                    ws.handle_action(
                                                        PaneAction::ToggleSidebarCollapsed,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child("‹"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .text_size(px(10.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.fg_dim)
                            .child("WORKSPACES"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .children(tab_rows),
                    )
                    .child(
                        div()
                            .flex_none()
                            .pt(px(8.0))
                            .border_t_1()
                            .border_color(theme.border)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(theme.fg_muted)
                                    .hover(|s| s.bg(theme.surface_hover).text_color(theme.fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|ws, _, _, cx| {
                                            ws.handle_action(PaneAction::TabNew, cx);
                                        }),
                                    )
                                    .child("+ New tab"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(theme.fg_muted)
                                            .hover(|s| {
                                                s.bg(theme.surface_hover).text_color(theme.fg)
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |ws, _, _, cx| {
                                                    ws.handle_action(
                                                        PaneAction::Split {
                                                            pane: focused_pane,
                                                            axis: SplitAxis::Vertical,
                                                        },
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child("┃"),
                                    )
                                    .child(
                                        div()
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(theme.fg_muted)
                                            .hover(|s| {
                                                s.bg(theme.surface_hover).text_color(theme.fg)
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |ws, _, _, cx| {
                                                    ws.handle_action(
                                                        PaneAction::Split {
                                                            pane: focused_pane,
                                                            axis: SplitAxis::Horizontal,
                                                        },
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child("━"),
                                    ),
                            ),
                    ),
            )
            .with_spring(
                "viminal-sidebar-w",
                SpringAnimation::new(CHROME_SPRING).to(target_w),
                |el, w| el.w(px(w.max(0.0))),
            )
            .into_any_element()
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::from_palette(&self.active_palette);
        let active_tab = self.tabs.active_tab();
        let focused = active_tab.tree.focused();

        if let Some(pane) = self.panes.get(&focused) {
            let fh = pane.read(cx).focus_handle().clone();
            if !fh.is_focused(window) {
                window.focus(&fh, cx);
            }
        }

        let content = if let Some(zoom_id) = active_tab.tree.zoomed() {
            self.render_node(&LayoutNode::Leaf(zoom_id), 1.0, focused, false, &theme)
        } else {
            let multi = active_tab.tree.len() > 1;
            self.render_node(active_tab.tree.root(), 1.0, focused, multi, &theme)
        };

        let show_chrome = self.config.ui.show_single_tab || self.tabs.len() > 1;
        let show_topbar = show_chrome && self.tab_layout == TabLayout::Topbar;
        let show_sidebar =
            show_chrome && self.tab_layout == TabLayout::Sidebar && !self.sidebar_collapsed;
        let show_collapsed_rail =
            show_chrome && self.tab_layout == TabLayout::Sidebar && self.sidebar_collapsed;

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.chassis)
            .child(self.render_topbar(&theme, show_topbar, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(self.render_sidebar(&theme, show_sidebar, cx))
                    .when(show_collapsed_rail, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .w(px(28.0))
                                .h_full()
                                .pt(px(8.0))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(theme.fg_muted)
                                        .hover(|s| s.bg(theme.surface_hover).text_color(theme.fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|ws, _, _, cx| {
                                                ws.handle_action(
                                                    PaneAction::ToggleSidebarCollapsed,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child("›"),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .h_full()
                            .pt(if show_topbar { px(0.0) } else { px(6.0) })
                            .pr(px(6.0))
                            .pb(px(6.0))
                            .pl(if show_sidebar || show_collapsed_rail {
                                px(0.0)
                            } else {
                                px(6.0)
                            })
                            .flex()
                            .child(content),
                    ),
            )
    }
}
