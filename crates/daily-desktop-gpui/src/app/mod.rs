mod chrome;
mod plugins;
mod session;
mod terminal;

use crate::canvas::board_model::{
    BoardDocument, BoardListResponse, BoardNodeKind, BoardSummary, DEFAULT_BOARD_ID,
};
use crate::canvas::stage::{CanvasStage, CanvasStageEvent, PinSpec};
use crate::codex::{self, QuotaWindow};
use crate::composer::Composer;
use crate::plugin_registry::{plugin_display_name, BuiltinPlugin};
use crate::sidecar::{self, Sidecar, WorkspaceProcess, WorkspaceRuntimes};
use crate::surfaces::plugin_surface::studio_sovereignty_strip;
use crate::terminal::{ClaudeQuota, SavedTerminal, TerminalSession};
use crate::workspace::{accept_snapshot, Interaction, SessionSnapshot, Snapshot};
use crate::{theme, ui};
use daily_app_protocol::events::EVENT_BOARDS_CHANGED;
use gpui::{
    div, prelude::*, px, rgb, App, Context, Entity, Global, KeyDownEvent, PathPromptOptions,
    ScrollHandle, Subscription, Task, Window, WindowBounds,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use terminal::OpenTerminal;
use tokio::runtime::Handle;
use tokio::sync::broadcast;

/// Registered by `main` so workspace windows can be spawned without creating a `main <-> app` cycle.
#[derive(Clone, Copy)]
pub struct WorkspaceOpener(fn(Handle, Option<PathBuf>, Option<WindowBounds>, &mut App));

impl Global for WorkspaceOpener {}

impl WorkspaceOpener {
    pub fn new(open: fn(Handle, Option<PathBuf>, Option<WindowBounds>, &mut App)) -> Self {
        Self(open)
    }

    pub fn open(
        &self,
        background: Handle,
        workspace: Option<PathBuf>,
        bounds: Option<WindowBounds>,
        cx: &mut App,
    ) {
        (self.0)(background, workspace, bounds, cx);
    }
}

/// Canonical single source of truth for which primary surface is active in the window.
#[derive(Clone)]
pub(super) enum ActiveSurface {
    Chat,
    Canvas,
    Terminal(String),
    Settings,
    Builtin(BuiltinPlugin),
    Extension(Entity<crate::extension::Extension>),
    Plugins,
    Project(Entity<crate::project::ProjectView>),
}

impl ActiveSurface {
    pub(super) fn is_chat(&self) -> bool {
        matches!(self, Self::Chat)
    }

    pub(super) fn is_canvas(&self) -> bool {
        matches!(self, Self::Canvas)
    }

    pub(super) fn is_file_mode(&self) -> bool {
        matches!(self, Self::Project(_))
    }

    pub(super) fn is_plugin_mode(&self) -> bool {
        matches!(self, Self::Builtin(_) | Self::Plugins | Self::Extension(_))
    }

    pub(super) fn is_secondary(&self) -> bool {
        !self.is_chat()
    }

    pub(super) fn active_terminal_id(&self) -> Option<&str> {
        match self {
            Self::Terminal(id) => Some(id.as_str()),
            _ => None,
        }
    }

    pub(super) fn active_builtin(&self) -> Option<BuiltinPlugin> {
        match self {
            Self::Builtin(plugin) => Some(*plugin),
            _ => None,
        }
    }

    pub(super) fn project_view(&self) -> Option<&Entity<crate::project::ProjectView>> {
        match self {
            Self::Project(view) => Some(view),
            _ => None,
        }
    }
}

pub struct Daily {
    pub(super) background: Handle,
    pub(super) preferences: crate::preferences::Preferences,
    pub(super) workspace: Option<PathBuf>,
    pub(super) connection: Option<Sidecar>,
    pub(super) terminal_connection: Option<Sidecar>,
    pub(super) terminal_observer: Option<Task<()>>,
    pub(super) terminal_error: Option<String>,
    pub(super) startup: Option<Task<()>>,
    pub(super) observer: Option<Task<()>>,
    pub(super) snapshot: Option<Snapshot>,
    pub(super) session: Option<SessionSnapshot>,
    pub(super) selected_session: Option<u64>,
    pub(super) session_generation: u64,
    pub(super) session_observer: Option<Task<()>>,
    pub(super) state_refreshing: bool,
    pub(super) repeat_session_refresh: bool,
    pub(super) required_state_revision: u64,
    pub(super) interactions: Vec<Interaction>,
    pub(super) composer: Entity<Composer>,
    pub(super) error: Option<String>,
    pub(super) loading: bool,
    pub(super) sending: bool,
    pub(super) opening_session: bool,
    pub(super) generation: u64,
    pub(super) terminals: Vec<TerminalSession>,
    pub(super) saved_terminals: Vec<SavedTerminal>,
    pub(super) codex_history: HashMap<String, Result<Vec<codex::Thread>, String>>,
    pub(super) claude_quota_task: Option<Task<()>>,
    pub(super) claude_quota: Option<ClaudeQuota>,
    terminal_views: HashMap<String, OpenTerminal>,
    pub(super) surface: ActiveSurface,
    pub(super) journal: Option<Entity<crate::journal::Journal>>,
    pub(super) writer: Option<Entity<crate::writer::Writer>>,
    pub(super) timeline: Option<Entity<crate::timeline::Timeline>>,
    pub(super) short_drama: Option<Entity<crate::short_drama::ShortDrama>>,
    pub(super) inbox: Option<Entity<crate::inbox::Inbox>>,
    pub(super) inbox_open: bool,
    pub(super) settings_editor: Option<Entity<crate::settings::SettingsEditor>>,
    pub(super) codex_quota_task: Option<Task<()>>,
    pub(super) codex_windows: Vec<QuotaWindow>,
    pub(super) codex_quota_updated: Option<chrono::DateTime<chrono::Local>>,
    pub(super) codex_quota_error: Option<String>,
    pub(super) quota_notices: HashSet<(&'static str, Option<u64>, u64)>,
    pub(super) quota_notice: Option<String>,
    /// The chat thread follows new output while the reader is at its bottom.
    pub(super) thread_scroll: ScrollHandle,
    pub(super) thread_session: Option<u64>,
    pub(super) thread_follow: bool,
    pub(super) thread_scrolled: bool,
    /// Spatial Canvas + Native CLI execution tree expansion state.
    pub(super) canvas_stage: Entity<CanvasStage>,
    pub(super) boards: Vec<BoardSummary>,
    pub(super) board_observer: Option<Task<()>>,
    pub(super) duplex_rail_open: bool,
    pub(super) attached_refs: Vec<String>,
    pub(super) expanded_trace_steps: HashSet<String>,
    pub(super) _canvas_subscription: Subscription,
    pub(super) _project_subscription: Option<Subscription>,
}

impl Daily {
    pub fn new(
        background: Handle,
        initial_workspace: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(Composer::new);
        // The send key reflects whether there is text to send.
        cx.observe(&composer, |_, _, cx| cx.notify()).detach();
        let canvas_stage = cx.new(CanvasStage::new);
        let canvas_subscription = cx.subscribe(&canvas_stage, |this, _, event, cx| match event {
            CanvasStageEvent::SaveBoard(doc) => {
                this.save_board(doc.clone(), cx);
            }
            CanvasStageEvent::FocusFile(path) => {
                this.inspect_workspace_path(path.clone(), cx);
            }
            CanvasStageEvent::FocusPlugin(plugin_id) => {
                if let Some(builtin) = BuiltinPlugin::from_id(plugin_id) {
                    this.open_builtin(builtin, cx);
                }
            }
            CanvasStageEvent::LassoContext(tokens) => {
                this.duplex_rail_open = true;
                for token in tokens {
                    this.attach_ref(token.clone(), cx);
                }
            }
        });
        let mut view = Self {
            background,
            preferences: crate::preferences::Preferences::load(),
            workspace: None,
            connection: None,
            terminal_connection: None,
            terminal_observer: None,
            terminal_error: None,
            startup: None,
            observer: None,
            snapshot: None,
            session: None,
            selected_session: None,
            session_generation: 0,
            session_observer: None,
            state_refreshing: false,
            repeat_session_refresh: false,
            required_state_revision: 0,
            interactions: Vec::new(),
            composer,
            error: None,
            loading: false,
            sending: false,
            opening_session: false,
            generation: 0,
            terminals: Vec::new(),
            saved_terminals: Vec::new(),
            codex_history: HashMap::new(),
            claude_quota_task: None,
            claude_quota: None,
            terminal_views: HashMap::new(),
            surface: ActiveSurface::Chat,
            journal: None,
            writer: None,
            timeline: None,
            short_drama: None,
            inbox: None,
            inbox_open: false,
            settings_editor: None,
            codex_quota_task: None,
            codex_windows: Vec::new(),
            codex_quota_updated: None,
            codex_quota_error: None,
            quota_notices: HashSet::new(),
            quota_notice: None,
            thread_scroll: ScrollHandle::new(),
            thread_session: None,
            thread_follow: true,
            thread_scrolled: false,
            canvas_stage,
            boards: Vec::new(),
            board_observer: None,
            duplex_rail_open: false,
            attached_refs: Vec::new(),
            expanded_trace_steps: HashSet::new(),
            _canvas_subscription: canvas_subscription,
            _project_subscription: None,
        };
        if let Some(workspace) = initial_workspace {
            view.connect(workspace, cx);
        }
        view
    }

    pub(super) fn set_surface(&mut self, next: ActiveSurface, cx: &mut Context<Self>) {
        if !matches!(next, ActiveSurface::Terminal(_)) {
            self.claude_quota_task = None;
            self.claude_quota = None;
        }
        if !matches!(next, ActiveSurface::Project(_)) {
            self._project_subscription = None;
        }
        self.surface = next;
        cx.notify();
    }

    pub(super) fn show_chat(&mut self, cx: &mut Context<Self>) {
        self.set_surface(ActiveSurface::Chat, cx);
    }

    pub fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let unsaved = self
            .journal
            .as_ref()
            .is_some_and(|journal| journal.read(cx).has_unsaved_changes(cx))
            || self
                .settings_editor
                .as_ref()
                .is_some_and(|settings| settings.read(cx).has_unsaved_changes(cx))
            || self
                .writer
                .as_ref()
                .is_some_and(|writer| writer.read(cx).has_unsaved_changes(cx))
            || self
                .short_drama
                .as_ref()
                .is_some_and(|studio| studio.read(cx).has_unsaved_changes(cx));
        if !unsaved {
            return true;
        }
        let response = window.prompt(
            gpui::PromptLevel::Warning,
            "关闭此窗口？",
            Some("有未保存的编辑。关闭窗口会丢弃这些编辑。"),
            &["取消", "关闭窗口"],
            cx,
        );
        cx.spawn_in(window, async move |_, cx| {
            if matches!(response.await, Ok(1)) {
                let _ = cx.update(|window, _| window.remove_window());
            }
        })
        .detach();
        false
    }

    pub fn workspace(&self) -> Option<&std::path::Path> {
        self.workspace.as_deref()
    }

    fn connect(&mut self, workspace: PathBuf, cx: &mut Context<Self>) {
        let restore_session = (self.workspace.as_ref() == Some(&workspace))
            .then_some(self.selected_session)
            .flatten();
        self.generation += 1;
        self.session_generation += 1;
        self.session_observer = None;
        self.session = None;
        self.selected_session = None;
        self.surface = ActiveSurface::Chat;
        self._project_subscription = None;
        self.journal = None;
        self.writer = None;
        self.timeline = None;
        self.short_drama = None;
        self.inbox = None;
        self.inbox_open = false;
        self.settings_editor = None;
        self.terminal_connection = None;
        self.terminal_observer = None;
        self.terminal_error = None;
        self.terminals.clear();
        self.saved_terminals.clear();
        self.codex_history.clear();
        self.claude_quota_task = None;
        self.claude_quota = None;
        self.terminal_views.clear();
        self.codex_quota_task = None;
        self.codex_windows.clear();
        self.codex_quota_updated = None;
        self.codex_quota_error = None;
        self.quota_notices.clear();
        self.quota_notice = None;
        self.boards.clear();
        self.board_observer = None;
        self.duplex_rail_open = false;
        self.attached_refs.clear();
        self.expanded_trace_steps.clear();
        self.thread_session = None;
        self.thread_follow = true;
        self.thread_scrolled = false;
        self.observer = None;
        self.connection = None;
        self.snapshot = None;
        self.state_refreshing = false;
        self.repeat_session_refresh = false;
        self.required_state_revision = 0;
        self.interactions.clear();
        self.error = None;
        self.sending = false;
        self.opening_session = false;
        self.workspace = Some(workspace.clone());
        self.connect_terminals(cx);
        self.loading = true;
        self.composer.update(cx, |composer, cx| composer.clear(cx));
        let runtimes = cx.global::<WorkspaceRuntimes>().clone();
        let start = self.background.spawn(async move {
            let client = runtimes.connect(workspace, WorkspaceProcess::Agent).await?;
            let (observation, snapshot) = client.observe_state::<Snapshot>(None).await?;
            Ok::<_, String>((client, observation, snapshot))
        });
        self.startup = Some(cx.spawn(async move |view, cx| {
            let result = start
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok((client, observation, snapshot)) => {
                        let failures = client.failure();
                        let events = client.events();
                        this.inbox = Some(cx.new(|cx| {
                            crate::inbox::Inbox::new(client.clone(), this.background.clone(), cx)
                        }));
                        this.connection = Some(client);
                        let preferred = restore_session.or(snapshot.workspace.active_session_id);
                        this.install_workspace_snapshot(snapshot, preferred, cx);
                        this.load_boards(DEFAULT_BOARD_ID.into(), cx);
                        this.observe_board_events(events, cx);
                        this.observe(observation, failures, cx);
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn observe(
        &mut self,
        mut observation: sidecar::StateObservation,
        mut failures: tokio::sync::watch::Receiver<Option<String>>,
        cx: &mut Context<Self>,
    ) {
        self.observer = Some(cx.spawn(async move |view, cx| loop {
            if let Some(error) = failures.borrow_and_update().clone() {
                let _ = view.update(cx, |this, cx| {
                    this.connection = None;
                    this.session_observer = None;
                    this.error = Some(error);
                    cx.notify();
                });
                break;
            }
            tokio::select! {
                update = observation.events.recv() => {
                    if view.update(cx, |this, cx| match update {
                        Ok(snapshot) => {
                            match serde_json::from_value::<Snapshot>((*snapshot).clone()) {
                                Ok(snapshot) => this.install_workspace_snapshot(
                                    snapshot,
                                    this.selected_session,
                                    cx,
                                ),
                                Err(error) => crate::log::warn(
                                    "workspace",
                                    "failed to decode workspace://state snapshot",
                                    error,
                                ),
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => this.refresh_workspace(cx),
                        Err(broadcast::error::RecvError::Closed) => {},
                    }).is_err() {
                        break;
                    }
                }
                changed = failures.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
            }
        }));
    }

    pub(super) fn install_workspace_snapshot(
        &mut self,
        snapshot: Snapshot,
        preferred: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let mut ids = snapshot
            .workspace
            .nodes
            .iter()
            .filter_map(|node| node.session_id);
        let selected = preferred
            .filter(|id| ids.clone().any(|candidate| candidate == *id))
            .or_else(|| ids.next());
        let scopes = snapshot.settings.scopes.clone();
        if accept_snapshot(&mut self.snapshot, snapshot) {
            if let Some(editor) = &self.settings_editor {
                editor.update(cx, |editor, cx| editor.sync_scopes(scopes, cx));
            }
            if self.selected_session != selected {
                self.select_session(selected, cx);
            }
            cx.notify();
        }
    }

    fn refresh_workspace(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.connection.clone() else {
            return;
        };
        let generation = self.generation;
        let request = self.background.spawn(async move {
            client
                .call::<Snapshot>("get_workspace_snapshot", json!({}))
                .await
        });
        cx.spawn(async move |view, cx| match request.await {
            Ok(Ok(snapshot)) => {
                let _ = view.update(cx, |this, cx| {
                    if this.generation == generation {
                        this.install_workspace_snapshot(snapshot, this.selected_session, cx);
                    }
                });
            }
            Ok(Err(error)) => crate::log::warn("workspace", "get_workspace_snapshot failed", error),
            Err(error) => crate::log::warn("workspace", "refresh_workspace task failed", error),
        })
        .detach();
    }

    pub(super) fn load_boards(&mut self, board_id: String, cx: &mut Context<Self>) {
        let Some(client) = self.connection.clone() else {
            return;
        };
        let generation = self.generation;
        let request = self.background.spawn(async move {
            let list = client
                .call::<BoardListResponse>("board_list", json!({}))
                .await?;
            let doc = client
                .call::<BoardDocument>("board_get", json!({ "input": { "id": board_id } }))
                .await?;
            Ok::<_, String>((list.boards, doc))
        });
        cx.spawn(async move |view, cx| match request.await {
            Ok(Ok((boards, doc))) => {
                let _ = view.update(cx, |this, cx| {
                    if this.generation != generation {
                        return;
                    }
                    this.boards = boards;
                    this.canvas_stage.update(cx, |stage, cx| {
                        stage.set_board(doc, cx);
                        if let Some(snapshot) = &this.snapshot {
                            stage.sync_worktrees(&snapshot.workspace.projects, cx);
                        }
                    });
                    cx.notify();
                });
            }
            Ok(Err(error)) => crate::log::warn("boards", "load_boards failed", error),
            Err(error) => crate::log::warn("boards", "load_boards task failed", error),
        })
        .detach();
    }

    fn observe_board_events(
        &mut self,
        mut events: broadcast::Receiver<std::sync::Arc<sidecar::Event>>,
        cx: &mut Context<Self>,
    ) {
        let generation = self.generation;
        self.board_observer = Some(cx.spawn(async move |view, cx| loop {
            let event = events.recv().await;
            let Ok(keep) = view.update(cx, |this, cx| {
                if this.generation != generation {
                    return false;
                }
                match event {
                    Ok(ev) if ev.name == EVENT_BOARDS_CHANGED => {
                        let current = this.canvas_stage.read(cx).board();
                        let deleted = ev.payload["deleted"].as_bool().unwrap_or(false);
                        let same_board =
                            ev.payload["boardId"].as_str() == Some(current.id.as_str());
                        let self_echo = !deleted
                            && same_board
                            && ev.payload["revision"]
                                .as_u64()
                                .is_some_and(|rev| rev <= current.revision);
                        if !self_echo {
                            let id = current.id.clone();
                            this.load_boards(id, cx);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let id = this.canvas_stage.read(cx).board().id.clone();
                        this.load_boards(id, cx);
                    }
                    Err(broadcast::error::RecvError::Closed) => return false,
                    _ => {}
                }
                true
            }) else {
                break;
            };
            if !keep {
                break;
            }
        }));
    }

    fn save_board(&mut self, doc: BoardDocument, cx: &mut Context<Self>) {
        let Some(client) = self.connection.clone() else {
            return;
        };
        let generation = self.generation;
        let request = self.background.spawn(async move {
            client
                .call::<BoardDocument>("board_save", json!({ "input": doc }))
                .await
        });
        cx.spawn(async move |view, cx| {
            match request.await.map_err(|e| e.to_string()).and_then(|res| res) {
                Ok(saved) => {
                    let _ = view.update(cx, |this, cx| {
                        if this.generation == generation {
                            this.canvas_stage
                                .update(cx, |stage, cx| stage.set_board(saved, cx));
                        }
                    });
                }
                Err(error) => {
                    let _ = view.update(cx, |this, cx| {
                        if this.generation == generation {
                            this.error = Some(error);
                            cx.notify();
                        }
                    });
                }
            }
        })
        .detach();
    }

    pub(super) fn open_canvas(&mut self, board_id: Option<String>, cx: &mut Context<Self>) {
        self.set_surface(ActiveSurface::Canvas, cx);
        if let Some(id) = board_id {
            self.load_boards(id, cx);
        }
    }

    pub(super) fn pin_plugin_to_board(&mut self, plugin: BuiltinPlugin, cx: &mut Context<Self>) {
        let plugin_id = plugin.id();
        let title = format!("{} · 置入工作面", plugin_display_name(plugin_id));
        self.canvas_stage.update(cx, |stage, cx| {
            stage.pin_node(
                PinSpec {
                    kind: BoardNodeKind::PluginSurface,
                    title,
                    subtitle: Some("来自全屏工作室置入".into()),
                    file_path: None,
                    plugin_id: Some(plugin_id.into()),
                    body: Some(
                        "与工作室共享同一持久对象与 CAS 租约，双击或点击「进入 ›」可随时返回。"
                            .into(),
                    ),
                },
                cx,
            );
        });
        self.open_canvas(None, cx);
    }

    pub(super) fn choose_directory(&mut self, project: bool, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                if project {
                    "添加项目"
                } else {
                    "打开工作区"
                }
                .into(),
            ),
        });
        cx.spawn(async move |view, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = view.update(cx, |this, cx| {
                if project {
                    this.change("add_project", json!({ "input": { "path": path } }), cx);
                } else {
                    let opener = *cx.global::<WorkspaceOpener>();
                    opener.open(this.background.clone(), Some(path), None, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn persist_preferences(&self) {
        let prefs = self.preferences.clone();
        self.background.spawn_blocking(move || {
            if let Err(error) = prefs.save() {
                crate::log::warn("preferences", "failed to save desktop preferences", error);
            }
        });
    }

    pub(super) fn toggle_theme_polarity(&mut self, cx: &mut Context<Self>) {
        self.preferences.theme = if self.preferences.theme == "dark" {
            "light".into()
        } else {
            "dark".into()
        };
        self.persist_preferences();
        cx.notify();
    }

    fn handle_global_key(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cmd = event.keystroke.modifiers.platform || event.keystroke.modifiers.control;
        let key = event.keystroke.key.as_str();
        let canvas_open = self.surface.is_canvas();
        if cmd {
            match key {
                "1" => self.show_chat(cx),
                "2" => self.open_canvas(None, cx),
                "3" => {
                    if let Some(project) = self
                        .snapshot
                        .as_ref()
                        .and_then(|s| s.workspace.projects.first())
                        .cloned()
                    {
                        self.inspect_project(
                            project.name,
                            crate::project::ProjectScope {
                                project_id: project.id,
                                checkout_id: None,
                            },
                            false,
                            cx,
                        );
                    }
                }
                "4" => {
                    if let Some(first_builtin) = self.snapshot.as_ref().and_then(|s| {
                        s.plugins
                            .installed
                            .iter()
                            .filter(|p| p.enabled)
                            .find_map(|p| BuiltinPlugin::from_id(&p.identifier))
                    }) {
                        self.open_builtin(first_builtin, cx);
                    }
                }
                "l" if canvas_open => {
                    self.canvas_stage
                        .update(cx, |stage, cx| stage.toggle_lock_selected(cx));
                }
                "=" | "+" if canvas_open => {
                    self.canvas_stage
                        .update(cx, |stage, cx| stage.zoom_by(1.16, cx));
                }
                "-" if canvas_open => {
                    self.canvas_stage
                        .update(cx, |stage, cx| stage.zoom_by(0.86, cx));
                }
                "0" if canvas_open => {
                    self.canvas_stage
                        .update(cx, |stage, cx| stage.reset_view(cx));
                }
                _ => {}
            }
        } else if key == "escape" && canvas_open {
            self.canvas_stage
                .update(cx, |stage, cx| stage.clear_selection(cx));
        }
    }
}

impl Render for Daily {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = self.preferences.theme == "dark"
            || self.preferences.theme == "system"
                && matches!(
                    window.appearance(),
                    gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
                );
        theme::set_dark(dark);
        let t = ui::t();
        let selected = self.selected_session;
        let showing_secondary_surface = self.surface.is_secondary();

        let mut notices = div().flex().flex_col().flex_none().gap(px(12.)).px(px(24.));
        if let Some(notice) = &self.quota_notice {
            notices = notices
                .pt(px(16.))
                .child(ui::notice("!", true, notice.clone()).child(
                    ui::key("dismiss-quota", "关闭提醒").on_click(cx.listener(|this, _, _, cx| {
                        this.quota_notice = None;
                        cx.notify();
                    })),
                ));
        }
        if let Some(error) = &self.terminal_error {
            notices = notices.pt(px(16.)).child(
                ui::notice("!", true, error.clone()).child(
                    ui::key("reconnect-terminals", "重新连接终端")
                        .on_click(cx.listener(|this, _, _, cx| this.connect_terminals(cx))),
                ),
            );
        }
        if let Some(error) = &self.error {
            let reconnect = self.connection.is_none() && self.workspace.is_some() && !self.loading;
            notices = notices
                .pt(px(16.))
                .child(ui::notice("!", true, error.clone()).when(reconnect, |row| {
                    row.child(ui::key("reconnect", "重新连接").on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some(workspace) = this.workspace.clone() {
                                this.connect(workspace, cx);
                            }
                        },
                    )))
                }));
        }

        let mut panel = ui::plate()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(notices);

        match self.surface.clone() {
            ActiveSurface::Canvas => {
                panel = panel.child(self.canvas_stage.clone());
            }
            ActiveSurface::Terminal(id) => {
                panel = self.render_terminal_panel(panel, &id, cx);
            }
            ActiveSurface::Settings => {
                if let Some(settings) = &self.settings_editor {
                    panel = panel.child(settings.clone());
                }
            }
            ActiveSurface::Builtin(plugin) => {
                let busy = self.active_plugin_busy(plugin, cx);
                let view = self.builtin_view(plugin);
                panel = panel
                    .child(
                        studio_sovereignty_strip(plugin.id(), busy).child(
                            ui::key("pin-studio-board", "+ 置入画板")
                                .h(px(24.))
                                .px(px(10.))
                                .text_size(px(11.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pin_plugin_to_board(plugin, cx);
                                })),
                        ),
                    )
                    .children(view);
            }
            ActiveSurface::Extension(extension) => {
                panel = panel.child(extension);
            }
            ActiveSurface::Plugins => {
                panel = panel.child(self.plugin_list(cx));
            }
            ActiveSurface::Project(view) => {
                panel = panel.child(view);
            }
            ActiveSurface::Chat => {
                panel = self.render_chat_panel(panel, cx);
            }
        }

        let workspace_row = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .when(!self.preferences.sidebar_collapsed, |row| {
                row.child(self.sidebar(selected, cx))
            })
            .child(panel)
            .when(showing_secondary_surface && self.duplex_rail_open, |row| {
                row.child(self.docked_duplex_rail(cx))
            })
            .when(self.inbox_open, |row| {
                row.when_some(self.inbox.clone(), |row, inbox| row.child(inbox))
            });

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(t.plate))
            .text_color(rgb(t.ink))
            .text_size(px(13.5))
            .line_height(px(20.))
            .on_key_down(cx.listener(Self::handle_global_key))
            .child(self.perimeter_bar(cx))
            .child(workspace_row)
    }
}

#[cfg(test)]
mod tests {
    use super::ActiveSurface;
    use crate::plugin_registry::BuiltinPlugin;

    #[test]
    fn active_surface_modes_are_mutually_exclusive() {
        let chat = ActiveSurface::Chat;
        assert!(chat.is_chat());
        assert!(!chat.is_secondary());
        assert!(!chat.is_canvas());
        assert!(!chat.is_plugin_mode());

        let canvas = ActiveSurface::Canvas;
        assert!(canvas.is_canvas());
        assert!(canvas.is_secondary());
        assert!(!canvas.is_plugin_mode());

        let term = ActiveSurface::Terminal("term-1".into());
        assert_eq!(term.active_terminal_id(), Some("term-1"));
        assert!(!term.is_chat());
        assert!(!term.is_plugin_mode());

        let builtin = ActiveSurface::Builtin(BuiltinPlugin::Writer);
        assert!(builtin.is_plugin_mode());
        assert_eq!(builtin.active_builtin(), Some(BuiltinPlugin::Writer));
        assert!(!builtin.is_canvas());

        let plugins = ActiveSurface::Plugins;
        assert!(plugins.is_plugin_mode());
        assert_eq!(plugins.active_builtin(), None);
    }
}
