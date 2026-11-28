use crate::canvas::board_model::{
    BoardDocument, BoardListResponse, BoardNodeKind, BoardSummary, DEFAULT_BOARD_ID,
};
use crate::canvas::stage::{CanvasStage, CanvasStageEvent, PinSpec};
use crate::codex::{self, QuotaWindow};
use crate::composer::Composer;
use crate::execution_trace::{
    active_watched_file, build_trace_steps, render_detail_block, status_glyph, turn_summary_meta,
    TraceKind,
};
use crate::project::ProjectViewEvent;
use crate::sidecar::{self, Sidecar, WorkspaceProcess, WorkspaceRuntimes};
use crate::surfaces::plugin_surface::{plugin_display_name, studio_sovereignty_strip};
use crate::terminal::{
    ClaudeQuota, SavedTerminal, TerminalHistory, TerminalOutput, TerminalProgram, TerminalSession,
    TerminalStatus, TerminalView,
};
use crate::workspace::{
    accept_snapshot, DeltaOutcome, Interaction, Node, SessionSnapshot, SessionUpdate, Snapshot,
    Turn,
};
use crate::{theme, ui};
use daily_app_protocol::events::{EVENT_BOARDS_CHANGED, EVENT_TERMINAL_CHANGED};
use gpui::{
    div, prelude::*, px, rgb, Context, Div, Entity, FontWeight, KeyDownEvent, PathPromptOptions,
    ScrollHandle, SharedString, Stateful, Subscription, Task, Window,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use tokio::runtime::Handle;
use tokio::sync::broadcast;

pub struct Daily {
    background: Handle,
    preferences: crate::preferences::Preferences,
    workspace: Option<PathBuf>,
    connection: Option<Sidecar>,
    terminal_connection: Option<Sidecar>,
    terminal_observer: Option<Task<()>>,
    terminal_error: Option<String>,
    startup: Option<Task<()>>,
    observer: Option<Task<()>>,
    snapshot: Option<Snapshot>,
    session: Option<SessionSnapshot>,
    selected_session: Option<u64>,
    session_generation: u64,
    session_observer: Option<Task<()>>,
    state_refreshing: bool,
    repeat_session_refresh: bool,
    required_state_revision: u64,
    interactions: Vec<Interaction>,
    composer: Entity<Composer>,
    error: Option<String>,
    loading: bool,
    sending: bool,
    opening_session: bool,
    generation: u64,
    terminals: Vec<TerminalSession>,
    saved_terminals: Vec<SavedTerminal>,
    codex_history: HashMap<String, Result<Vec<codex::Thread>, String>>,
    claude_quota_task: Option<Task<()>>,
    claude_quota: Option<ClaudeQuota>,
    terminal_views: HashMap<String, OpenTerminal>,
    active_terminal: Option<String>,
    project_view: Option<Entity<crate::project::ProjectView>>,
    journal: Option<Entity<crate::journal::Journal>>,
    writer: Option<Entity<crate::writer::Writer>>,
    timeline: Option<Entity<crate::timeline::Timeline>>,
    short_drama: Option<Entity<crate::short_drama::ShortDrama>>,
    builtin_open: Option<BuiltinPlugin>,
    plugins_open: bool,
    extension: Option<Entity<crate::extension::Extension>>,
    inbox: Option<Entity<crate::inbox::Inbox>>,
    inbox_open: bool,
    settings_editor: Option<Entity<crate::settings::SettingsEditor>>,
    settings_open: bool,
    codex_quota_task: Option<Task<()>>,
    codex_windows: Vec<QuotaWindow>,
    codex_quota_updated: Option<chrono::DateTime<chrono::Local>>,
    codex_quota_error: Option<String>,
    quota_notices: HashSet<(&'static str, Option<u64>, u64)>,
    quota_notice: Option<String>,
    /// The chat thread follows new output while the reader is at its bottom.
    thread_scroll: ScrollHandle,
    thread_session: Option<u64>,
    thread_follow: bool,
    thread_scrolled: bool,
    /// Spatial Canvas + Native CLI execution tree expansion state.
    canvas_stage: Entity<CanvasStage>,
    canvas_open: bool,
    boards: Vec<BoardSummary>,
    board_observer: Option<Task<()>>,
    duplex_rail_open: bool,
    attached_refs: Vec<String>,
    expanded_trace_steps: HashSet<String>,
    _canvas_subscription: Subscription,
    _project_subscription: Option<Subscription>,
}

#[derive(Clone, Copy, PartialEq)]
enum BuiltinPlugin {
    Journal,
    Writer,
    Timeline,
    ShortDrama,
}

impl BuiltinPlugin {
    fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            crate::journal::PLUGIN_ID => Self::Journal,
            crate::writer::ID => Self::Writer,
            crate::timeline::ID => Self::Timeline,
            crate::short_drama::ID => Self::ShortDrama,
            _ => return None,
        })
    }
}

struct OpenTerminal {
    view: Entity<TerminalView>,
    newest: u64,
    restoring: bool,
    observer: Option<Task<()>>,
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
                this.canvas_open = false;
                this.inspect_workspace_path(path.clone(), cx);
            }
            CanvasStageEvent::FocusPlugin(plugin_id) => {
                this.canvas_open = false;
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
            active_terminal: None,
            project_view: None,
            journal: None,
            writer: None,
            timeline: None,
            short_drama: None,
            builtin_open: None,
            plugins_open: false,
            extension: None,
            inbox: None,
            inbox_open: false,
            settings_editor: None,
            settings_open: false,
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
            canvas_open: false,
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
                .is_some_and(|writer| writer.read(cx).dirty(cx))
            || self
                .short_drama
                .as_ref()
                .is_some_and(|studio| studio.read(cx).dirty(cx));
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
        self.active_terminal = None;
        self.project_view = None;
        self.journal = None;
        self.writer = None;
        self.timeline = None;
        self.short_drama = None;
        self.builtin_open = None;
        self.plugins_open = false;
        self.settings_open = false;
        self.extension = None;
        self.inbox = None;
        self.settings_editor = None;
        self.settings_open = false;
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
        self.boards.clear();
        self.board_observer = None;
        self.canvas_open = false;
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

    fn install_workspace_snapshot(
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
        if accept_snapshot(&mut self.snapshot, snapshot) {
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

    fn select_session(&mut self, session_id: Option<u64>, cx: &mut Context<Self>) {
        if self.selected_session == session_id && (self.session.is_some() || self.opening_session) {
            return;
        }
        self.selected_session = session_id;
        self.session = None;
        self.interactions.clear();
        self.session_generation += 1;
        self.session_observer = None;
        self.state_refreshing = false;
        self.repeat_session_refresh = false;
        self.required_state_revision = 0;
        self.opening_session = false;
        self.sending = false;
        self.composer.update(cx, |composer, cx| composer.clear(cx));
        let (Some(id), Some(client)) = (session_id, self.connection.clone()) else {
            cx.notify();
            return;
        };
        self.opening_session = true;
        let generation = self.session_generation;
        let started = self
            .background
            .spawn(async move { client.observe_state::<SessionSnapshot>(Some(id)).await });
        self.session_observer = Some(cx.spawn(async move |view, cx| {
            let result = started
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let Ok(Some(mut observation)) = view.update(cx, |this, cx| {
                if this.session_generation != generation {
                    return None;
                }
                this.opening_session = false;
                cx.notify();
                match result {
                    Ok((observation, mut snapshot)) => {
                        this.interactions = std::mem::take(&mut snapshot.harness_interactions);
                        accept_snapshot(&mut this.session, snapshot);
                        this.sync_optical_rail(cx);
                        Some(observation)
                    }
                    Err(error) => {
                        this.error = Some(error);
                        None
                    }
                }
            }) else {
                return;
            };
            loop {
                let update = observation.events.recv().await;
                let Ok(keep) = view.update(cx, |this, cx| {
                    if this.session_generation != generation {
                        return false;
                    }
                    match update {
                        Ok(update) => {
                            match serde_json::from_value::<SessionUpdate>((*update).clone()) {
                                Ok(update) => this.apply_session_update(update, cx),
                                Err(error) => crate::log::warn(
                                    "session",
                                    "failed to decode session://state update",
                                    error,
                                ),
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            this.repeat_session_refresh = this.state_refreshing;
                            this.refresh(cx);
                        }
                        Err(broadcast::error::RecvError::Closed) => return false,
                    }
                    true
                }) else {
                    break;
                };
                if !keep {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn apply_session_update(&mut self, event: SessionUpdate, cx: &mut Context<Self>) {
        let revision = match event {
            SessionUpdate::InteractionsChanged => {
                self.repeat_session_refresh = self.state_refreshing;
                self.refresh(cx);
                return;
            }
            SessionUpdate::Changed { revision } => {
                if self
                    .session
                    .as_ref()
                    .is_some_and(|session| session.revision >= revision)
                {
                    return;
                }
                revision
            }
            SessionUpdate::Delta { delta } => {
                let revision = delta.revision;
                match self
                    .session
                    .as_mut()
                    .map_or(DeltaOutcome::NeedsSnapshot, |state| state.apply(*delta))
                {
                    DeltaOutcome::Applied => {
                        self.sync_optical_rail(cx);
                        cx.notify();
                        return;
                    }
                    DeltaOutcome::Ignored => return,
                    DeltaOutcome::NeedsSnapshot => revision,
                }
            }
        };
        self.required_state_revision = self.required_state_revision.max(revision);
        self.refresh(cx);
    }

    fn load_boards(&mut self, board_id: String, cx: &mut Context<Self>) {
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

    fn open_canvas(&mut self, board_id: Option<String>, cx: &mut Context<Self>) {
        self.canvas_open = true;
        self.active_terminal = None;
        self.claude_quota_task = None;
        self.builtin_open = None;
        self.plugins_open = false;
        self.settings_open = false;
        self.extension = None;
        self.project_view = None;
        if let Some(id) = board_id {
            self.load_boards(id, cx);
        }
        cx.notify();
    }

    fn pin_plugin_to_board(&mut self, plugin: BuiltinPlugin, cx: &mut Context<Self>) {
        let plugin_id = match plugin {
            BuiltinPlugin::Writer => crate::writer::ID,
            BuiltinPlugin::Timeline => crate::timeline::ID,
            BuiltinPlugin::Journal => crate::journal::PLUGIN_ID,
            BuiltinPlugin::ShortDrama => crate::short_drama::ID,
        };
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
                        "与工作室共享同一持久对象与 CAS 租约，双击或点击「展开工作室」可随时返回。"
                            .into(),
                    ),
                },
                cx,
            );
        });
        self.open_canvas(None, cx);
    }

    /// Renders a turn's native Agent-CLI execution path (thinking, tool calls + paired
    /// observations, inline approvals, checkpoint recovery) as a crisp vertical tree.
    fn render_turn_trace(&self, session_id: u64, turn: &Turn, cx: &Context<Self>) -> Option<Div> {
        let t = ui::t();
        let steps = build_trace_steps(turn);
        let step_count = steps.len();
        let running = matches!(
            turn.status.as_str(),
            "running" | "queued" | "waiting_async_tool"
        );
        let failed = turn.status == "failed";
        if steps.is_empty() && !running && !failed {
            return None;
        }

        let agent_label = turn
            .agent_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("agent");
        let (head_dot, head_color) = if turn.status == "waiting_async_tool" {
            ("◐", t.gate_cutaway)
        } else if running {
            ("●", t.loom_active)
        } else if failed {
            ("✕", t.ghost_rose)
        } else {
            ("✓", t.datum_verdigris)
        };

        let mut tree = div()
            .ml(px(4.))
            .pl(px(12.))
            .border_l(px(1.))
            .border_color(rgb(t.line_shell))
            .flex()
            .flex_col()
            .gap(px(4.));

        for step in steps {
            let expanded = self.expanded_trace_steps.contains(&step.key);
            let has_detail = step.input_detail.is_some() || step.output_detail.is_some();
            let (glyph, glyph_color) = status_glyph(step.status);
            let key_toggle = step.key.clone();
            let file_jump = step.file_path.clone();

            let verb_color = match step.kind {
                TraceKind::Thought => t.ink_3,
                TraceKind::Error => t.ghost_rose,
                TraceKind::Approval => t.gate_cutaway,
                _ => t.ink,
            };

            let row = div()
                .id(SharedString::from(format!("trace-row-{}", step.key)))
                .min_h(px(22.))
                .px(px(6.))
                .py(px(2.))
                .rounded(px(3.))
                .flex()
                .items_center()
                .gap(px(8.))
                .when(has_detail, |r| {
                    r.cursor_pointer()
                        .hover(|s| s.bg(rgb(t.well)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded_trace_steps.remove(&key_toggle) {
                                this.expanded_trace_steps.insert(key_toggle.clone());
                            }
                            cx.notify();
                        }))
                })
                .child(
                    div()
                        .w(px(12.))
                        .flex_none()
                        .font_family(theme::MONO)
                        .text_size(px(11.))
                        .text_color(rgb(glyph_color))
                        .child(glyph),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(theme::MONO)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(verb_color))
                        .child(step.verb),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(theme::MONO)
                        .text_size(px(11.5))
                        .text_color(rgb(t.ink_2))
                        .child(step.target),
                )
                .when_some(file_jump, |r, path| {
                    r.child(
                        div()
                            .id(SharedString::from(format!("trace-open-{}", step.key)))
                            .flex_none()
                            .font_family(theme::MONO)
                            .text_size(px(10.5))
                            .text_color(rgb(t.signal_ink))
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.inspect_workspace_path(path.clone(), cx);
                            }))
                            .child("打开 ›"),
                    )
                })
                .when(has_detail, |r| {
                    r.child(
                        div()
                            .flex_none()
                            .font_family(theme::MONO)
                            .text_size(px(10.))
                            .text_color(rgb(t.ink_3))
                            .child(if expanded { "收起" } else { "详情" }),
                    )
                });

            let mut item = div().flex().flex_col().gap(px(4.)).child(row);
            if expanded {
                if let Some(input) = &step.input_detail {
                    item = item.child(div().pl(px(20.)).child(render_detail_block(input)));
                }
                if let Some(output) = &step.output_detail {
                    item = item.child(div().pl(px(20.)).child(render_detail_block(output)));
                }
            }
            tree = tree.child(item);
        }

        if failed {
            let turn_id = turn.id;
            let code = turn.error_code.clone().unwrap_or_else(|| "执行中断".into());
            tree = tree.child(
                div()
                    .px(px(6.))
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .font_family(theme::MONO)
                            .text_size(px(11.5))
                            .text_color(rgb(t.ghost_rose))
                            .child(format!("已中断 ({code}) · 可复用已完成步骤")),
                    )
                    .child(
                        ui::key(
                            SharedString::from(format!("continue-turn-{turn_id}")),
                            "从检查点继续",
                        )
                        .h(px(24.))
                        .px(px(8.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.continue_turn(session_id, turn_id, cx);
                        })),
                    ),
            );
        }

        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .font_family(theme::MONO)
                        .text_size(px(11.))
                        .child(div().text_color(rgb(head_color)).child(head_dot))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(t.ink_2))
                                .child(agent_label.to_owned()),
                        )
                        .child(
                            div()
                                .text_color(rgb(t.ink_3))
                                .child(turn_summary_meta(turn, step_count)),
                        ),
                )
                .child(tree),
        )
    }

    fn handle_global_key(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cmd = event.keystroke.modifiers.platform || event.keystroke.modifiers.control;
        let key = event.keystroke.key.as_str();
        if cmd {
            match key {
                "1" => {
                    self.show_chat();
                    cx.notify();
                }
                "2" => {
                    self.open_canvas(None, cx);
                }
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
                "l" if self.canvas_open => {
                    self.canvas_stage
                        .update(cx, |stage, cx| stage.toggle_lock_selected(cx));
                }
                "=" | "+" if self.canvas_open => {
                    self.canvas_stage
                        .update(cx, |stage, cx| stage.zoom_by(1.16, cx));
                }
                "-" if self.canvas_open => {
                    self.canvas_stage
                        .update(cx, |stage, cx| stage.zoom_by(0.86, cx));
                }
                "0" if self.canvas_open => {
                    self.canvas_stage
                        .update(cx, |stage, cx| stage.reset_view(cx));
                }
                _ => {}
            }
        } else if key == "escape" && self.canvas_open {
            self.canvas_stage
                .update(cx, |stage, cx| stage.clear_selection(cx));
        }
    }

    fn sync_optical_rail(&mut self, cx: &mut Context<Self>) {
        let hint = active_watched_file(
            self.session
                .as_ref()
                .and_then(|state| state.session.turns.last()),
        );
        if let Some(project_view) = &self.project_view {
            project_view.update(cx, |view, cx| view.set_agent_watching(hint.clone(), cx));
        }
        self.canvas_stage.update(cx, |stage, cx| {
            stage.sync_agent_state(hint, cx);
        });
    }

    fn continue_turn(&mut self, session_id: u64, turn_id: u64, cx: &mut Context<Self>) {
        self.change(
            "continue_session_turn",
            json!({ "input": { "sessionId": session_id, "turnId": turn_id } }),
            cx,
        );
    }

    fn attach_ref(&mut self, reference: String, cx: &mut Context<Self>) {
        if !reference.trim().is_empty() && !self.attached_refs.contains(&reference) {
            self.attached_refs.push(reference);
            cx.notify();
        }
    }

    fn inspect_workspace_path(&mut self, path: String, cx: &mut Context<Self>) {
        if let Some(project_view) = &self.project_view {
            project_view.update(cx, |view, cx| view.open_file(path, cx));
            return;
        }
        let Some(project) = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.workspace.projects.first())
            .cloned()
        else {
            return;
        };
        self.inspect_project(
            project.name,
            crate::project::ProjectScope {
                project_id: project.id,
                checkout_id: None,
            },
            false,
            cx,
        );
        if let Some(project_view) = &self.project_view {
            project_view.update(cx, |view, cx| view.open_file(path, cx));
        }
    }

    fn persist_preferences(&self) {
        let prefs = self.preferences.clone();
        self.background.spawn_blocking(move || {
            if let Err(error) = prefs.save() {
                crate::log::warn("preferences", "failed to save desktop preferences", error);
            }
        });
    }

    fn toggle_theme_polarity(&mut self, cx: &mut Context<Self>) {
        self.preferences.theme = if self.preferences.theme == "dark" {
            "light".into()
        } else {
            "dark".into()
        };
        self.persist_preferences();
        cx.notify();
    }

    fn respond_to_interaction(
        &mut self,
        request_id: String,
        option_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.connection.clone() else {
            return;
        };
        let generation = self.generation;
        let request = self.background.spawn(async move {
            client.call::<Value>("harness_respond_interaction", json!({"input": {
                "requestId": request_id, "optionId": option_id, "cancelled": option_id.is_none(),
            }})).await
        });
        cx.spawn(async move |view, cx| {
            let error = match request.await {
                Ok(Err(error)) => error,
                Err(error) => error.to_string(),
                _ => return,
            };
            let _ = view.update(cx, |this, cx| {
                if generation == this.generation {
                    this.error = Some(error);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn interaction_card(&self, interaction: &Interaction, cx: &Context<Self>) -> impl IntoElement {
        let title = interaction.tool_name.clone().map_or_else(
            || "需要确认".to_string(),
            |name| format!("需要确认 · {name}"),
        );
        let request_id = interaction.request_id.clone();
        let confirm = interaction.options.iter().position(|option| {
            let id = option.option_id.to_lowercase();
            id.starts_with("allow") || id.starts_with("approve") || id == "yes"
        });
        let mut actions = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .px(px(12.))
            .pt(px(10.))
            .pb(px(10.));
        for (index, option) in interaction.options.iter().enumerate() {
            let request = request_id.clone();
            let option_id = option.option_id.clone();
            let id = SharedString::from(format!("{request}:{option_id}"));
            let control = if Some(index) == confirm {
                ui::dyed(id, option.name.clone())
            } else {
                ui::key(id, option.name.clone())
            };
            actions = actions.child(control.h(px(28.)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.respond_to_interaction(request.clone(), Some(option_id.clone()), cx)
                },
            )));
        }
        let request = request_id.clone();
        actions = actions.child(
            ui::key(SharedString::from(format!("cancel-{request_id}")), "取消")
                .h(px(28.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.respond_to_interaction(request.clone(), None, cx)
                })),
        );
        ui::gate(title)
            .child(
                div()
                    .px(px(12.))
                    .pt(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(19.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(interaction.title.clone()),
                    )
                    .when_some(interaction.raw_input.as_ref(), |el, input| {
                        let text = serde_json::to_string_pretty(input).unwrap_or_default();
                        let truncated: String = text.chars().take(3_000).collect();
                        el.child(render_detail_block(&truncated))
                    }),
            )
            .child(actions)
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(id)) = (self.connection.clone(), self.selected_session) else {
            return;
        };
        if self.state_refreshing {
            return;
        }
        self.state_refreshing = true;
        let generation = self.session_generation;
        let request = self.background.spawn(async move {
            client
                .call::<SessionSnapshot>("get_session_snapshot", json!({"input":{"sessionId":id}}))
                .await
        });
        cx.spawn(async move |view, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |this, cx| {
                if generation != this.session_generation {
                    return;
                }
                this.state_refreshing = false;
                match result {
                    Ok(mut snapshot) => {
                        this.interactions = std::mem::take(&mut snapshot.harness_interactions);
                        accept_snapshot(&mut this.session, snapshot);
                        this.sync_optical_rail(cx);
                        if std::mem::take(&mut this.repeat_session_refresh)
                            || this
                                .session
                                .as_ref()
                                .is_none_or(|state| state.revision < this.required_state_revision)
                        {
                            this.refresh(cx);
                        }
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn connect_terminals(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        self.terminal_error = None;
        let generation = self.generation;
        let runtimes = cx.global::<WorkspaceRuntimes>().clone();
        let start = self.background.spawn(async move {
            runtimes
                .connect(workspace, WorkspaceProcess::Terminal)
                .await
        });
        self.terminal_observer = Some(cx.spawn(async move |view, cx| {
            let result = start.await.map_err(|error| error.to_string()).and_then(|result| result);
            let Ok(Some((mut events, mut failure))) = view.update(cx, |this, cx| {
                if this.generation != generation { return None; }
                match result {
                    Ok(client) => {
                        let events = client.events();
                        let failure = client.failure();
                        this.terminal_connection = Some(client);
                        this.list_terminals(cx);
                        this.list_saved_terminals(cx);
                        Some((events, failure))
                    }
                    Err(error) => { this.terminal_error = Some(error); cx.notify(); None }
                }
            }) else { return; };
            loop {
                if let Some(error) = failure.borrow_and_update().clone() {
                    let _ = view.update(cx, |this, cx| {
                        this.terminal_connection = None;
                        this.terminal_views.clear();
                        this.terminals.clear();
                        this.active_terminal = None;
                        this.terminal_error = Some(error);
                        cx.notify();
                    });
                    break;
                }
                tokio::select! {
                    event = events.recv() => {
                        if view.update(cx, |this, cx| match event {
                            Ok(event) if event.name == EVENT_TERMINAL_CHANGED => this.list_terminals(cx),
                            Err(broadcast::error::RecvError::Lagged(_)) => this.list_terminals(cx),
                            _ => {}
                        }).is_err() { break; }
                    }
                    changed = failure.changed() => {
                        if changed.is_err() { break; }
                    }
                }
            }
        }));
    }

    fn list_terminals(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.terminal_connection.clone() else {
            return;
        };
        let generation = self.generation;
        let request = self.background.spawn(async move {
            client
                .call::<Vec<TerminalSession>>("terminal_list", json!({}))
                .await
        });
        cx.spawn(async move |view, cx| match request.await {
            Ok(Ok(terminals)) => {
                let _ = view.update(cx, |this, cx| {
                    if generation == this.generation {
                        this.terminals = terminals;
                        cx.notify();
                    }
                });
            }
            Ok(Err(error)) => crate::log::warn("terminal", "terminal_list failed", error),
            Err(error) => crate::log::warn("terminal", "list_terminals task failed", error),
        })
        .detach();
    }

    fn list_saved_terminals(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.terminal_connection.clone() else {
            return;
        };
        let generation = self.generation;
        let request = self.background.spawn(async move {
            client
                .call::<Vec<SavedTerminal>>("terminal_saved_sessions", json!({}))
                .await
        });
        cx.spawn(async move |view, cx| {
            let Ok(Ok(saved)) = request.await else {
                return;
            };
            let _ = view.update(cx, |this, cx| {
                if generation == this.generation {
                    this.saved_terminals = saved;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn start_terminal(
        &mut self,
        project: String,
        cwd: String,
        program: String,
        saved: Option<SavedTerminal>,
        cx: &mut Context<Self>,
    ) {
        if program == "codex" && self.codex_quota_task.is_none() {
            self.watch_codex_quota(PathBuf::from(&cwd), cx);
        }
        let Some(client) = self.terminal_connection.clone() else {
            return;
        };
        let generation = self.generation;
        let request = self.background.spawn(async move {
            client
                .call::<TerminalSession>(
                    "terminal_create",
                    json!({ "input": {
                "projectId": project, "cwd": cwd, "program": program, "cols": 100, "rows": 28,
                "resumeId": saved.as_ref().map(|session| &session.session_id),
                "title": saved.as_ref().map(|session| &session.title),
            } }),
                )
                .await
        });
        cx.spawn(async move |view, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                match result {
                    Ok(terminal) => {
                        let id = terminal.id.clone();
                        if !this.terminals.iter().any(|existing| existing.id == id) {
                            this.terminals.push(terminal);
                        }
                        this.open_terminal(&id, cx);
                        this.list_saved_terminals(cx);
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn quota_notice(&mut self, provider: &'static str, windows: &[QuotaWindow]) {
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        self.quota_notices.retain(|(_, _, end)| *end > now);
        for quota in windows {
            if let Some(reset) = quota.resets_at {
                if quota.used_percent >= 95.
                    && reset > now
                    && self
                        .quota_notices
                        .insert((provider, quota.window_duration_mins, reset))
                {
                    self.quota_notice = Some(format!(
                        "{provider} {}额度已用 {:.0}%",
                        quota.label(),
                        quota.used_percent
                    ));
                }
            }
        }
    }

    fn watch_codex_quota(&mut self, cwd: PathBuf, cx: &mut Context<Self>) {
        let (updates, mut stream) = tokio::sync::mpsc::channel(8);
        self.background.spawn(async move {
            let result = match codex::executable() {
                Some(executable) => codex::watch(&executable, &cwd, &updates).await,
                None => Err("未找到 Codex CLI".into()),
            };
            if let Err(error) = result {
                let _ = updates.send(Err(error)).await;
            }
        });
        let generation = self.generation;
        self.codex_quota_task = Some(cx.spawn(async move |view, cx| {
            while let Some(update) = stream.recv().await {
                if view
                    .update(cx, |this, cx| {
                        match update {
                            Ok(windows) => {
                                this.quota_notice("Codex", &windows);
                                this.codex_windows = windows;
                                this.codex_quota_updated = Some(chrono::Local::now());
                                this.codex_quota_error = None;
                            }
                            Err(error) => this.codex_quota_error = Some(error),
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
            let _ = view.update(cx, |this, cx| {
                if this.generation == generation {
                    this.codex_quota_task = None;
                    cx.notify();
                }
            });
        }));
    }

    fn open_terminal(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.terminal_views.contains_key(id) {
            let Some(client) = self.terminal_connection.clone() else {
                return;
            };
            let Some(terminal) = self.terminals.iter().find(|terminal| terminal.id == id) else {
                return;
            };
            let view = cx.new(|cx| TerminalView::new(terminal, client, &self.background, cx));
            self.terminal_views.insert(
                id.into(),
                OpenTerminal {
                    view,
                    newest: 0,
                    restoring: false,
                    observer: None,
                },
            );
        }
        if self
            .terminal_views
            .get(id)
            .is_some_and(|terminal| terminal.observer.is_none())
        {
            self.attach_terminal(id.to_owned(), cx);
        }
        if self.active_terminal.as_deref() != Some(id) {
            self.claude_quota_task = None;
            self.claude_quota = None;
            if self
                .terminals
                .iter()
                .any(|terminal| terminal.id == id && terminal.program == TerminalProgram::Claude)
            {
                self.watch_claude_quota(id.to_owned(), cx);
            }
        }
        self.canvas_open = false;
        self.project_view = None;
        self.builtin_open = None;
        self.plugins_open = false;
        self.settings_open = false;
        self.extension = None;
        self.active_terminal = Some(id.into());
        self.error = None;
        cx.notify();
    }

    fn watch_claude_quota(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.terminal_connection.clone() else {
            return;
        };
        let (updates, mut stream) = tokio::sync::mpsc::channel(2);
        self.background.spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(4));
            loop {
                tokio::select! {
                    _ = updates.closed() => break,
                    _ = interval.tick() => {
                        let result = client.call::<Option<ClaudeQuota>>("terminal_claude_quota", json!({ "input": { "id": id } })).await;
                        if updates.send(result).await.is_err() { break; }
                    }
                }
            }
        });
        self.claude_quota_task = Some(cx.spawn(async move |view, cx| {
            while let Some(result) = stream.recv().await {
                match result {
                    Ok(quota) => {
                        if view
                            .update(cx, |this, cx| {
                                if let Some(quota) = &quota {
                                    this.quota_notice("Claude", &quota.windows);
                                }
                                this.claude_quota = quota;
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(error) => {
                        crate::log::warn("terminal", "terminal_claude_quota failed", error);
                    }
                }
            }
        }));
    }

    fn close_terminal(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.terminal_connection.clone() else {
            return;
        };
        let generation = self.generation;
        let closing = id.clone();
        let request = self.background.spawn(async move {
            client
                .call::<Value>("terminal_close", json!({ "input": { "id": closing } }))
                .await
        });
        cx.spawn(async move |view, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                match result {
                    Ok(_) => {
                        this.terminal_views.remove(&id);
                        this.terminals.retain(|terminal| terminal.id != id);
                        if this.active_terminal.as_deref() == Some(&id) {
                            this.active_terminal = None;
                            this.claude_quota_task = None;
                        }
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn attach_terminal(&mut self, id: String, cx: &mut Context<Self>) {
        let (Some(client), Some(terminal)) = (
            self.terminal_connection.clone(),
            self.terminal_views.get_mut(&id),
        ) else {
            return;
        };
        let generation = self.generation;
        let terminal_id = id.clone();
        let request = self.background.spawn(async move {
            client
                .observe_terminal::<TerminalHistory>(terminal_id)
                .await
        });
        terminal.observer = Some(cx.spawn(async move |view, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let Ok(Some(mut observation)) = view.update(cx, |this, cx| {
                if this.generation != generation {
                    return None;
                }
                let terminal = this.terminal_views.get_mut(&id)?;
                match result {
                    Ok((observation, history)) => {
                        terminal
                            .view
                            .update(cx, |view, cx| view.restore(history, cx));
                        Some(observation)
                    }
                    Err(error) => {
                        terminal.observer = None;
                        this.error = Some(error);
                        cx.notify();
                        None
                    }
                }
            }) else {
                return;
            };
            loop {
                let update = observation.events.recv().await;
                let Ok(keep) = view.update(cx, |this, cx| {
                    if this.generation != generation || !this.terminal_views.contains_key(&id) {
                        return false;
                    }
                    match update {
                        Ok(payload) => {
                            match serde_json::from_value::<TerminalOutput>((*payload).clone()) {
                                Ok(output) => this.terminal_output(output, cx),
                                Err(error) => crate::log::warn(
                                    "terminal",
                                    "failed to decode terminal://output payload",
                                    error,
                                ),
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            this.restore_terminal(id.clone(), cx)
                        }
                        Err(broadcast::error::RecvError::Closed) => return false,
                    }
                    true
                }) else {
                    break;
                };
                if !keep {
                    break;
                }
            }
        }));
    }

    fn terminal_output(&mut self, output: TerminalOutput, cx: &mut Context<Self>) {
        let id = output.id.clone();
        let Some(terminal) = self.terminal_views.get_mut(&id) else {
            return;
        };
        terminal.newest = terminal.newest.max(output.end_offset());
        if !terminal.view.update(cx, |view, cx| view.output(output, cx)) {
            self.restore_terminal(id, cx);
        }
    }

    fn restore_terminal(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.terminal_connection.clone() else {
            return;
        };
        let Some(terminal) = self.terminal_views.get_mut(&id) else {
            return;
        };
        if terminal.restoring {
            return;
        }
        terminal.restoring = true;
        let generation = self.generation;
        let terminal_id = id.clone();
        let request = self.background.spawn(async move {
            client
                .call::<TerminalHistory>(
                    "terminal_history",
                    json!({ "input": { "id": terminal_id } }),
                )
                .await
        });
        cx.spawn(async move |view, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                let Some(terminal) = this.terminal_views.get_mut(&id) else {
                    return;
                };
                terminal.restoring = false;
                match result {
                    Ok(history) => {
                        let end = history.end_offset;
                        terminal
                            .view
                            .update(cx, |view, cx| view.restore(history, cx));
                        let offset = terminal.view.read(cx).offset();
                        if offset >= end && terminal.newest > offset {
                            this.restore_terminal(id, cx);
                        }
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_directory(&mut self, project: bool, cx: &mut Context<Self>) {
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
                    crate::open_workspace(this.background.clone(), Some(path), None, cx);
                }
            });
        })
        .detach();
    }

    fn show_chat(&mut self) {
        self.canvas_open = false;
        self.active_terminal = None;
        self.project_view = None;
        self.builtin_open = None;
        self.plugins_open = false;
        self.settings_open = false;
        self.extension = None;
        self.claude_quota_task = None;
    }

    fn new_session(&mut self, project_id: Option<String>, cx: &mut Context<Self>) {
        self.new_session_in_checkout(project_id, None, cx);
    }

    fn new_session_in_checkout(
        &mut self,
        project_id: Option<String>,
        checkout_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.workspace.root_id)
        else {
            return;
        };
        self.show_chat();
        self.change(
            "create_workspace_node",
            json!({ "input": {
                "parentId": root,
                "kind": "session",
                "name": "新会话",
                "projectId": project_id,
                "checkoutId": checkout_id,
            } }),
            cx,
        );
    }

    fn change(&mut self, method: &'static str, params: Value, cx: &mut Context<Self>) {
        let Some(client) = self.connection.clone() else {
            return;
        };
        let generation = self.generation;
        let request = self
            .background
            .spawn(async move { client.call::<Snapshot>(method, params).await });
        cx.spawn(async move |view, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                match result {
                    Ok(snapshot)
                        if matches!(
                            method,
                            "create_workspace_node" | "add_project" | "create_worktree_session"
                        ) =>
                    {
                        let id = snapshot.workspace.active_session_id;
                        this.install_workspace_snapshot(snapshot, this.selected_session, cx);
                        this.select_session(id, cx);
                    }
                    Ok(_) => {}
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().map(|state| &state.session) else {
            return;
        };
        let Some(client) = self.connection.clone() else {
            return;
        };
        let raw = self.composer.read(cx).text().trim().to_string();
        if self.sending || self.opening_session || session.has_running_turn || raw.is_empty() {
            return;
        }
        let prompt = if self.attached_refs.is_empty() {
            raw.clone()
        } else {
            format!("[上下文: {}]\n{}", self.attached_refs.join(" "), raw)
        };
        let session_id = session.id;
        self.sending = true;
        let sent_text = raw;
        self.attached_refs.clear();
        let generation = self.session_generation;
        let request = self.background.spawn(async move {
            client
                .call::<Value>(
                    "run_session_turn",
                    json!({ "input": {
                "sessionId": session_id,
                "text": prompt,
                "images": [],
            } }),
                )
                .await
        });
        cx.spawn(async move |view, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |this, cx| {
                if generation != this.session_generation {
                    return;
                }
                this.sending = false;
                match result {
                    Ok(_) => this.composer.update(cx, |composer, cx| {
                        if composer.text().trim() == sent_text {
                            composer.clear(cx);
                        }
                    }),
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn session_row(
        &self,
        node: &Node,
        selected: Option<u64>,
        nested: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let session_id = node.session_id;
        let active = selected.is_some() && selected == session_id;
        ui::nav_row(("session", node.id), active)
            .when(nested, |row| row.pl(px(16.)))
            .child(div().flex_1().min_w_0().truncate().child(node.name.clone()))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(session_id) = session_id {
                    this.show_chat();
                    this.select_session(Some(session_id), cx);
                }
            }))
    }

    fn load_codex_history(&mut self, project_id: String, cwd: String, cx: &mut Context<Self>) {
        let generation = self.generation;
        let query = self
            .background
            .spawn(async move { codex::project_threads(std::path::Path::new(&cwd)).await });
        cx.spawn(async move |view, cx| {
            let result = query
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |this, cx| {
                if generation == this.generation {
                    this.codex_history.insert(project_id, result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn saved_terminal_button(&self, saved: &SavedTerminal, cx: &Context<Self>) -> impl IntoElement {
        let entry = saved.clone();
        ui::nav_row(
            SharedString::from(format!("saved-{}", saved.session_id)),
            false,
        )
        .pl(px(16.))
        .child(ui::label("RESUME"))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(saved.title.clone()),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            this.start_terminal(
                entry.project_id.clone(),
                entry.cwd.clone(),
                entry.program.as_str().to_string(),
                Some(entry.clone()),
                cx,
            );
        }))
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.connection.clone() else {
            return;
        };
        let Some(snapshot) = self.snapshot.as_ref() else {
            return;
        };
        if self.settings_editor.is_none() {
            let scopes = snapshot.settings.scopes.clone();
            self.settings_editor = Some(cx.new(|cx| {
                crate::settings::SettingsEditor::new(client, self.background.clone(), scopes, cx)
            }));
        }
        self.canvas_open = false;
        self.active_terminal = None;
        self.claude_quota_task = None;
        self.builtin_open = None;
        self.plugins_open = false;
        self.extension = None;
        self.project_view = None;
        self.settings_open = true;
        cx.notify();
    }

    fn inspect_project(
        &mut self,
        name: String,
        scope: crate::project::ProjectScope,
        changes: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.connection.clone() else {
            return;
        };
        self.canvas_open = false;
        self.active_terminal = None;
        self.claude_quota_task = None;
        self.builtin_open = None;
        self.plugins_open = false;
        self.settings_open = false;
        self.extension = None;
        let hint = active_watched_file(
            self.session
                .as_ref()
                .and_then(|state| state.session.turns.last()),
        );
        let project_view = cx.new(|cx| {
            let mut view = crate::project::ProjectView::new(
                name,
                scope,
                client,
                self.background.clone(),
                changes,
                cx,
            );
            view.set_agent_watching(hint, cx);
            view
        });
        self._project_subscription =
            Some(
                cx.subscribe(&project_view, |this, _, event, cx| match event {
                    ProjectViewEvent::AttachReference(reference) => {
                        this.duplex_rail_open = true;
                        this.attach_ref(reference.clone(), cx);
                    }
                    ProjectViewEvent::PinFileToBoard { path, snippet } => {
                        this.canvas_stage.update(cx, |stage, cx| {
                            stage.pin_node(
                                PinSpec {
                                    kind: BoardNodeKind::FileSheet,
                                    title: format!("文件 · {path}"),
                                    subtitle: Some("已置入空间画板".into()),
                                    file_path: Some(path.clone()),
                                    plugin_id: None,
                                    body: Some(snippet.clone()),
                                },
                                cx,
                            );
                        });
                        this.open_canvas(None, cx);
                    }
                }),
            );
        self.project_view = Some(project_view);
        cx.notify();
    }

    fn open_builtin(&mut self, plugin: BuiltinPlugin, cx: &mut Context<Self>) {
        let Some(client) = self.connection.clone() else {
            return;
        };
        let background = self.background.clone();
        match plugin {
            BuiltinPlugin::Journal => {
                let Some(workspace) = self.workspace.clone() else {
                    return;
                };
                self.journal.get_or_insert_with(|| {
                    let host =
                        crate::plugin_host::PluginHost::new(client, crate::journal::PLUGIN_ID);
                    cx.new(|cx| crate::journal::Journal::new(host, workspace, background, cx))
                });
            }
            BuiltinPlugin::Writer => {
                self.writer.get_or_insert_with(|| {
                    let host = crate::plugin_host::PluginHost::new(client, crate::writer::ID);
                    cx.new(|cx| crate::writer::Writer::new(host, background, cx))
                });
            }
            BuiltinPlugin::Timeline => {
                let timeline = self.timeline.get_or_insert_with(|| {
                    let host = crate::plugin_host::PluginHost::new(client, crate::timeline::ID);
                    cx.new(|cx| crate::timeline::Timeline::new(host, background, cx))
                });
                timeline.update(cx, |timeline, cx| timeline.refresh(cx));
            }
            BuiltinPlugin::ShortDrama => {
                self.short_drama.get_or_insert_with(|| {
                    let host = crate::plugin_host::PluginHost::new(client, crate::short_drama::ID);
                    cx.new(|cx| crate::short_drama::ShortDrama::new(host, background, cx))
                });
            }
        }
        self.canvas_open = false;
        self.builtin_open = Some(plugin);
        self.plugins_open = false;
        self.settings_open = false;
        self.active_terminal = None;
        self.claude_quota_task = None;
        self.project_view = None;
        self.extension = None;
        cx.notify();
    }

    fn install_native_plugin(&mut self, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择原生扩展的 plugin.json".into()),
        });
        cx.spawn(async move |view, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = view.update(cx, |this, cx| {
                this.change(
                    "native_plugin_install",
                    json!({"input": {"manifestPath": path}}),
                    cx,
                );
            });
        })
        .detach();
    }

    fn open_extension(&mut self, id: String, view: String, name: String, cx: &mut Context<Self>) {
        let Some(client) = self.connection.clone() else {
            return;
        };
        self.extension = Some(cx.new(|cx| {
            crate::extension::Extension::new(client, self.background.clone(), id, view, name, cx)
        }));
        self.plugins_open = false;
        self.settings_open = false;
        cx.notify();
    }

    fn plugin_list(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let mut rows = div()
            .id("installed-plugins")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .px(px(24.))
            .py(px(8.))
            .overflow_y_scroll();
        if let Some(snapshot) = &self.snapshot {
            for plugin in &snapshot.plugins.installed {
                let builtin = BuiltinPlugin::from_id(&plugin.identifier);
                let native = plugin
                    .entry
                    .as_deref()
                    .is_some_and(|entry| entry.ends_with(".wasm"));
                let extension_view = plugin.contributes.views.first().map(|view| view.id.clone());
                let extension_name = plugin.name.clone();
                let extension_id = plugin.identifier.clone();
                let toggle_id = plugin.identifier.clone();
                let remove_id = plugin.identifier.clone();
                let plugin_id = plugin.identifier.clone();
                let enabled = plugin.enabled;
                let (word, color) = if !native && builtin.is_none() {
                    ("PORTING", t.status_idle)
                } else if enabled {
                    ("ON", t.status_online)
                } else {
                    ("OFF", t.status_idle)
                };
                let kind = if native {
                    "原生扩展"
                } else if builtin.is_some() || plugin.built_in {
                    "内置插件"
                } else {
                    "插件 · 待移植"
                };
                let group = SharedString::from(format!("plugin-row-{plugin_id}"));
                let remove = ui::key(
                    SharedString::from(format!("remove-extension-{remove_id}")),
                    "卸载",
                )
                .on_click(cx.listener(move |_, _, window, cx| {
                    let prompt = window.prompt(
                        gpui::PromptLevel::Warning,
                        "卸载这个扩展？",
                        Some("扩展保存的文件仍留在工作区。"),
                        &["取消", "卸载"],
                        cx,
                    );
                    let id = remove_id.clone();
                    cx.spawn(async move |view, cx| {
                        if matches!(prompt.await, Ok(1)) {
                            let _ = view.update(cx, |this, cx| {
                                this.change(
                                    "uninstall_plugin",
                                    json!({"input": {"pluginId": id}}),
                                    cx,
                                )
                            });
                        }
                    })
                    .detach();
                }));
                let toggle = ui::key(
                    SharedString::from(format!("toggle-extension-{toggle_id}")),
                    if enabled { "停用" } else { "启用" },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change(
                        if enabled {
                            "disable_plugin"
                        } else {
                            "enable_plugin"
                        },
                        json!({"input": {"pluginId": toggle_id}}),
                        cx,
                    );
                }));
                rows = rows.child(
                    div()
                        .group(group.clone())
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .min_h(px(48.))
                        .py(px(8.))
                        .border_b(px(1.))
                        .border_color(rgb(t.line_shell))
                        .child(ui::cat_square(
                            crate::theme::plugin_cat(&plugin.identifier),
                            18.,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(14.))
                                        .line_height(px(20.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .truncate()
                                        .child(plugin.name.clone()),
                                )
                                .child(ui::muted(kind)),
                        )
                        .child(ui::status(word, color))
                        .when_some(builtin.filter(|_| enabled), |row, builtin| {
                            row.child(
                                ui::key(SharedString::from(format!("open-{plugin_id}")), "打开")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_builtin(builtin, cx)
                                    })),
                            )
                        })
                        .when(builtin.is_some() && !enabled, |row| {
                            row.child(
                                ui::key(SharedString::from(format!("enable-{plugin_id}")), "启用")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.change(
                                            "enable_plugin",
                                            json!({"input":{"pluginId":plugin_id}}),
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .when(native && enabled, |row| {
                            row.when(extension_view.is_some(), |row| {
                                row.child(
                                    ui::key(
                                        SharedString::from(format!(
                                            "open-extension-{extension_id}"
                                        )),
                                        "打开",
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            if let Some(view) = &extension_view {
                                                this.open_extension(
                                                    extension_id.clone(),
                                                    view.clone(),
                                                    extension_name.clone(),
                                                    cx,
                                                );
                                            }
                                        },
                                    )),
                                )
                            })
                        })
                        .when(native, |row| {
                            row.child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .when(enabled, |reveal| {
                                        reveal
                                            .opacity(0.)
                                            .group_hover(group.clone(), |style| style.opacity(1.))
                                    })
                                    .child(toggle),
                            )
                            .child(
                                div()
                                    .opacity(0.)
                                    .group_hover(group, |style| style.opacity(1.))
                                    .child(remove),
                            )
                        }),
                );
            }
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                ui::view_header()
                    .child(div().flex_1().child(ui::heading("插件")))
                    .child(
                        ui::key("install-native-plugin", "安装原生扩展").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.install_native_plugin(cx);
                            },
                        )),
                    ),
            )
            .child(rows)
    }

    fn terminal_actions(
        &self,
        project: &crate::workspace::Project,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let buttons = [("shell", "终端"), ("codex", "Codex"), ("claude", "Claude")];
        div()
            .flex()
            .flex_wrap()
            .gap_x(px(10.))
            .pl(px(16.))
            .children(buttons.map(|(program, label)| {
                let id = project.id.clone();
                let cwd = project.path.clone();
                quiet(SharedString::from(format!("launch-{program}-{id}")), label).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.start_terminal(id.clone(), cwd.clone(), program.into(), None, cx);
                    }),
                )
            }))
    }

    fn sidebar(&self, selected: Option<u64>, cx: &Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let workspace_name = self
            .workspace
            .as_ref()
            .and_then(|path| path.file_name())
            .map_or_else(
                || "未打开工作区".into(),
                |name| name.to_string_lossy().to_string(),
            );
        let lamp = if self.loading {
            t.status_pending
        } else if self.connection.is_some() {
            t.status_online
        } else if self.workspace.is_some() {
            t.status_error
        } else {
            t.status_idle
        };

        let mut list = div()
            .id("workspaces")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(12.))
            .px(px(8.))
            .py(px(10.))
            .overflow_y_scroll();

        if let Some(snapshot) = &self.snapshot {
            list = list.child(
                ui::key("new-session", "+ 新会话")
                    .w_full()
                    .justify_start()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.new_session(None, cx);
                    })),
            );

            let loose: Vec<_> = snapshot
                .workspace
                .nodes
                .iter()
                .filter(|node| node.session_id.is_some() && node.project_id.is_none())
                .collect();
            if !loose.is_empty() {
                list = list.child(
                    section("会话").children(
                        loose
                            .into_iter()
                            .map(|node| self.session_row(node, selected, false, cx)),
                    ),
                );
            }

            let active_board_id = self.canvas_stage.read(cx).board().id.clone();
            let board_entries: Vec<(String, String, usize)> = if self.boards.is_empty() {
                vec![(
                    DEFAULT_BOARD_ID.into(),
                    "主空间画板".into(),
                    self.canvas_stage.read(cx).board().nodes.len(),
                )]
            } else {
                self.boards
                    .iter()
                    .map(|b| (b.id.clone(), b.title.clone(), b.node_count))
                    .collect()
            };
            list = list.child(section("画板").children(board_entries.into_iter().map(
                |(id, title, count)| {
                    let is_current = self.canvas_open && active_board_id == id;
                    let target = id.clone();
                    ui::nav_row(SharedString::from(format!("board-nav-{id}")), is_current)
                        .child(div().flex_1().min_w_0().truncate().child(title))
                        .child(ui::mono(format!("{count}")))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_canvas(Some(target.clone()), cx);
                        }))
                },
            )));

            let mut projects = div().flex().flex_col().flex_none().gap(px(2.)).child(
                div()
                    .group("projects-head")
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(8.))
                    .child(ui::label("项目"))
                    .child(
                        div()
                            .id("add-project")
                            .cursor_pointer()
                            .font_family(theme::MONO)
                            .text_size(px(12.))
                            .text_color(rgb(t.ink_2))
                            .hover(|s| s.text_color(rgb(t.ink)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.choose_directory(true, cx);
                            }))
                            .child("+"),
                    ),
            );
            for project in &snapshot.workspace.projects {
                let project_id = project.id.clone();
                let group = SharedString::from(format!("project-{}", project.id));
                let mut block = div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(2.))
                    .child(
                        div()
                            .group(group.clone())
                            .h(px(26.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(project.name.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("new-session-{}", project.id)))
                                    .cursor_pointer()
                                    .font_family(theme::MONO)
                                    .text_size(px(12.))
                                    .text_color(rgb(t.ink_3))
                                    .opacity(0.)
                                    .group_hover(group, |style| style.opacity(1.))
                                    .hover(|s| s.text_color(rgb(t.ink)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.new_session(Some(project_id.clone()), cx);
                                    }))
                                    .child("+"),
                            ),
                    )
                    .children(
                        snapshot
                            .workspace
                            .nodes
                            .iter()
                            .filter(|node| {
                                node.session_id.is_some()
                                    && node.project_id.as_deref() == Some(&project.id)
                            })
                            .map(|node| self.session_row(node, selected, true, cx)),
                    )
                    .children(project.checkouts.iter().map(|checkout| {
                        let project_id = project.id.clone();
                        let checkout_id = checkout.id.clone();
                        let scope = crate::project::ProjectScope {
                            project_id: project_id.clone(),
                            checkout_id: Some(checkout_id.clone()),
                        };
                        let branch = checkout.branch.clone();
                        div()
                            .pl(px(16.))
                            .pr(px(6.))
                            .h(px(24.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(ui::mono(checkout.branch.clone()).flex_1().truncate())
                            .child(
                                quiet(
                                    SharedString::from(format!("worktree-changes-{checkout_id}")),
                                    "Diff",
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.inspect_project(
                                            branch.clone(),
                                            scope.clone(),
                                            true,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                quiet(
                                    SharedString::from(format!("worktree-chat-{checkout_id}")),
                                    "+会话",
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.new_session_in_checkout(
                                            Some(project_id.clone()),
                                            Some(checkout_id.clone()),
                                            cx,
                                        );
                                    },
                                )),
                            )
                    }))
                    .children(
                        self.saved_terminals
                            .iter()
                            .filter(|saved| {
                                saved.project_id == project.id
                                    && !self.terminals.iter().any(|terminal| {
                                        terminal.session_id.as_deref()
                                            == Some(saved.session_id.as_str())
                                            && terminal.status != TerminalStatus::Exited
                                    })
                            })
                            .map(|saved| self.saved_terminal_button(saved, cx)),
                    );
                if let Some(history) = self.codex_history.get(&project.id) {
                    block = match history {
                        Ok(threads) if threads.is_empty() => {
                            block.child(ui::muted("无 Codex 历史").pl(px(16.)))
                        }
                        Ok(threads) => block.children(threads.iter().map(|thread| {
                            let title = thread
                                .name
                                .as_deref()
                                .filter(|name| !name.is_empty())
                                .unwrap_or_else(|| {
                                    if thread.preview.is_empty() {
                                        &thread.id
                                    } else {
                                        &thread.preview
                                    }
                                });
                            let title = title.chars().take(65).collect();
                            self.saved_terminal_button(
                                &SavedTerminal {
                                    session_id: thread.id.clone(),
                                    project_id: project.id.clone(),
                                    cwd: project.path.clone(),
                                    title,
                                    program: TerminalProgram::Codex,
                                },
                                cx,
                            )
                        })),
                        Err(error) => block.child(ui::error(error.clone()).pl(px(16.))),
                    };
                }
                let inspect = [("文件", false), ("Diff", true)].map(|(label, changes)| {
                    let id = project.id.clone();
                    let name = project.name.clone();
                    quiet(SharedString::from(format!("inspect-{changes}-{id}")), label).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.inspect_project(
                                name.clone(),
                                crate::project::ProjectScope {
                                    project_id: id.clone(),
                                    checkout_id: None,
                                },
                                changes,
                                cx,
                            )
                        }),
                    )
                });
                let history = {
                    let id = project.id.clone();
                    let cwd = project.path.clone();
                    quiet(SharedString::from(format!("codex-history-{id}")), "Codex").on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.load_codex_history(id.clone(), cwd.clone(), cx)
                        }),
                    )
                };
                let wt_btn = {
                    let id = project.id.clone();
                    quiet(SharedString::from(format!("create-worktree-{id}")), "+WT").on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.show_chat();
                            this.change(
                                "create_worktree_session",
                                json!({"input": {
                                    "projectId": id,
                                    "requestId": uuid::Uuid::new_v4().to_string(),
                                }}),
                                cx,
                            );
                        }),
                    )
                };
                block = block.child(self.terminal_actions(project, cx)).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x(px(10.))
                        .pl(px(16.))
                        .children(inspect)
                        .child(wt_btn)
                        .child(history),
                );
                projects = projects.child(block);
            }
            list = list.child(projects);

            if !self.terminals.is_empty() {
                list = list.child(section("终端").children(self.terminals.iter().map(
                    |terminal| {
                        let id = terminal.id.clone();
                        let exited = terminal.status == TerminalStatus::Exited;
                        ui::nav_row(
                            SharedString::from(terminal.id.clone()),
                            self.active_terminal.as_deref() == Some(&terminal.id),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(terminal.title.clone()),
                        )
                        .child(ui::led(if exited {
                            t.status_idle
                        } else {
                            t.status_online
                        }))
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_terminal(&id, cx);
                                if let Some(terminal) = this.terminal_views.get(&id) {
                                    let focus = terminal.view.read(cx).focus().clone();
                                    window.focus(&focus, cx);
                                }
                            },
                        ))
                    },
                )));
            }

            let spaces: Vec<_> = snapshot
                .plugins
                .installed
                .iter()
                .filter(|plugin| plugin.enabled)
                .filter_map(|plugin| {
                    BuiltinPlugin::from_id(&plugin.identifier).map(|builtin| (builtin, plugin))
                })
                .collect();
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(2.))
                    .child(
                        div()
                            .h(px(22.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .px(px(8.))
                            .child(ui::label("插件"))
                            .child(quiet("plugin-directory", "管理").on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.canvas_open = false;
                                    this.plugins_open = true;
                                    this.settings_open = false;
                                    this.extension = None;
                                    this.builtin_open = None;
                                    this.active_terminal = None;
                                    this.claude_quota_task = None;
                                    this.project_view = None;
                                    cx.notify();
                                },
                            ))),
                    )
                    .children(spaces.into_iter().map(|(builtin, plugin)| {
                        ui::nav_row(
                            SharedString::from(format!("space-{}", plugin.identifier)),
                            self.builtin_open == Some(builtin),
                        )
                        .child(ui::cat_square(
                            crate::theme::plugin_cat(&plugin.identifier),
                            8.,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(plugin.name.clone()),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.open_builtin(builtin, cx)))
                    })),
            );
        }

        let inbox_active = self
            .inbox
            .as_ref()
            .is_some_and(|inbox| inbox.read(cx).has_active());

        let footer = div()
            .h(px(34.))
            .flex_none()
            .px(px(10.))
            .border_t(px(1.))
            .border_color(rgb(t.line_shell))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(ui::led(lamp))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(theme::MONO)
                    .text_size(px(11.))
                    .text_color(rgb(t.ink_2))
                    .child(workspace_name),
            )
            .when(self.snapshot.is_some(), |bar| {
                bar.child(
                    quiet(
                        "workspace-tasks",
                        if inbox_active { "任务●" } else { "任务" },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.inbox_open = !this.inbox_open;
                        cx.notify();
                    })),
                )
                .child(
                    quiet("open-settings", "设置").on_click(cx.listener(|this, _, _, cx| {
                        this.open_settings(cx);
                    })),
                )
            });

        div()
            .w(px(self.preferences.sidebar_width))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(t.shell))
            .border_r(px(1.))
            .border_color(rgb(t.line_shell))
            .flex()
            .flex_col()
            .child(list)
            .child(footer)
    }

    /// Single quiet 36px top perimeter bar: flat underline tabs, zero round pills.
    fn perimeter_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let workspace_name = self
            .workspace
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or_else(|| "未打开".into(), |n| n.to_string_lossy().to_string());

        let is_canvas_mode = self.canvas_open;
        let is_file_mode = !is_canvas_mode && self.project_view.is_some();
        let is_plugin_mode = !is_canvas_mode
            && (self.builtin_open.is_some() || self.plugins_open || self.extension.is_some());
        let is_chat_mode = !is_canvas_mode
            && !is_file_mode
            && !is_plugin_mode
            && self.active_terminal.is_none()
            && !self.settings_open;
        let has_first_project = self
            .snapshot
            .as_ref()
            .is_some_and(|s| !s.workspace.projects.is_empty());

        let running = self
            .session
            .as_ref()
            .is_some_and(|s| s.session.has_running_turn);
        let awaiting = !self.interactions.is_empty();
        let (status_word, status_color) = if awaiting {
            ("等待确认", t.gate_cutaway)
        } else if running {
            ("执行中", t.loom_active)
        } else {
            ("就绪", t.status_idle)
        };

        div()
            .h(px(36.))
            .flex_none()
            .px(px(12.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .bg(rgb(t.shell))
            .border_b(px(1.))
            .border_color(rgb(t.line_shell))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .id("toggle-sidebar-top")
                            .px(px(4.))
                            .py(px(2.))
                            .rounded(px(3.))
                            .cursor_pointer()
                            .font_family(theme::MONO)
                            .text_size(px(12.))
                            .text_color(rgb(t.ink_2))
                            .hover(|s| s.bg(rgb(t.well)).text_color(rgb(t.ink)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.preferences.sidebar_collapsed =
                                    !this.preferences.sidebar_collapsed;
                                this.persist_preferences();
                                cx.notify();
                            }))
                            .child("☰"),
                    )
                    .child(
                        div()
                            .font_family(theme::MONO)
                            .text_size(px(12.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(t.ink))
                            .child("DAILY"),
                    )
                    .child(ui::mono(format!("/ {workspace_name}")))
                    .child(quiet("open-workspace-top", "切换").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.choose_directory(false, cx);
                        },
                    ))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        ui::top_tab("mode-chat", "对话", is_chat_mode).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.show_chat();
                                cx.notify();
                            },
                        )),
                    )
                    .child(ui::top_tab("mode-canvas", "画板", is_canvas_mode).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.open_canvas(None, cx);
                        }),
                    ))
                    .child(
                        ui::top_tab("mode-files", "文件", is_file_mode).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(project) = this
                                    .snapshot
                                    .as_ref()
                                    .and_then(|s| s.workspace.projects.first())
                                    .cloned()
                                {
                                    this.inspect_project(
                                        project.name,
                                        crate::project::ProjectScope {
                                            project_id: project.id,
                                            checkout_id: None,
                                        },
                                        false,
                                        cx,
                                    );
                                } else if !has_first_project {
                                    this.choose_directory(true, cx);
                                }
                            },
                        )),
                    )
                    .child(
                        ui::top_tab("mode-plugins", "插件", is_plugin_mode).on_click(cx.listener(
                            |this, _, _, cx| {
                                if this.builtin_open.is_none() && !this.plugins_open {
                                    if let Some(first_builtin) =
                                        this.snapshot.as_ref().and_then(|s| {
                                            s.plugins
                                                .installed
                                                .iter()
                                                .filter(|p| p.enabled)
                                                .find_map(|p| BuiltinPlugin::from_id(&p.identifier))
                                        })
                                    {
                                        this.open_builtin(first_builtin, cx);
                                    } else {
                                        this.canvas_open = false;
                                        this.plugins_open = true;
                                        this.project_view = None;
                                        this.settings_open = false;
                                        this.active_terminal = None;
                                        cx.notify();
                                    }
                                }
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(ui::status(status_word, status_color))
                    .when(!is_chat_mode, |right| {
                        right.child(
                            quiet(
                                "toggle-cli-rail",
                                if self.duplex_rail_open {
                                    "收起执行栏"
                                } else {
                                    "执行栏"
                                },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.duplex_rail_open = !this.duplex_rail_open;
                                cx.notify();
                            })),
                        )
                    })
                    .child(
                        quiet("toggle-polarity", if t.dark { "浅色" } else { "深色" }).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.toggle_theme_polarity(cx);
                            }),
                        ),
                    ),
            )
    }

    /// Clean flat input bar with context reference tags.
    fn omnibar(
        &self,
        session_id: Option<u64>,
        running: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = ui::t();
        let can_send = session_id.is_some()
            && !self.sending
            && !self.opening_session
            && !running
            && !self.composer.read(cx).text().trim().is_empty();

        let quick_context = self
            .project_view
            .as_ref()
            .and_then(|view| view.read(cx).current_file_path())
            .map(|p| format!("#{p}"))
            .or_else(|| {
                self.builtin_open.map(|plugin| match plugin {
                    BuiltinPlugin::Writer => "@Writer".into(),
                    BuiltinPlugin::Timeline => "@Timeline".into(),
                    BuiltinPlugin::Journal => "@Journal".into(),
                    BuiltinPlugin::ShortDrama => "@ShortDrama".into(),
                })
            });

        let has_pills = !self.attached_refs.is_empty() || quick_context.is_some();
        let mut pills = div().flex().flex_wrap().items_center().gap(px(6.));
        for (idx, item) in self.attached_refs.iter().enumerate() {
            let accent = if item.starts_with('#') {
                t.datum_verdigris
            } else {
                t.loom_active
            };
            pills = pills.child(
                ui::datum_pill(
                    SharedString::from(format!("ctx-pill-{idx}")),
                    format!("{item} ×"),
                    accent,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if idx < this.attached_refs.len() {
                        this.attached_refs.remove(idx);
                        cx.notify();
                    }
                })),
            );
        }
        if let Some(ctx_ref) = quick_context {
            if !self.attached_refs.contains(&ctx_ref) {
                let target = ctx_ref.clone();
                pills = pills.child(
                    ui::datum_pill("ctx-quick-add", format!("+ {ctx_ref}"), t.signal).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.attach_ref(target.clone(), cx);
                        }),
                    ),
                );
            }
        }

        let send = if can_send {
            ui::dyed("send", "发送")
                .h(px(34.))
                .px(px(14.))
                .on_click(cx.listener(|this, _, _, cx| this.send(cx)))
        } else {
            ui::key_off("send", "发送").h(px(34.)).px(px(14.))
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .when(has_pills, |box_el| box_el.child(pills))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(self.composer.clone()))
                    .when_some(session_id.filter(|_| running), |row, sid| {
                        row.child(
                            ui::key("stop-turn", "停止")
                                .h(px(34.))
                                .px(px(10.))
                                .text_color(rgb(t.status_error))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.change(
                                        "stop_session_turn",
                                        json!({"input": {"sessionId": sid}}),
                                        cx,
                                    );
                                })),
                        )
                    })
                    .child(send),
            )
    }

    /// Flat 340px side CLI execution rail docked beside Canvas / Files / Plugins when toggled on.
    fn docked_duplex_rail(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let session = self.session.as_ref().map(|state| &state.session);
        let session_id = session.map(|s| s.id);
        let running = session.is_some_and(|s| s.has_running_turn);
        let latest_turn = session.and_then(|s| s.turns.last());
        let latest_trace = session_id
            .zip(latest_turn)
            .and_then(|(sid, turn)| self.render_turn_trace(sid, turn, cx));
        let latest_text = session.and_then(|s| {
            s.turns
                .last()
                .filter(|turn| !turn.partial_response.is_empty())
                .map(|turn| turn.partial_response.clone())
                .or_else(|| {
                    s.messages
                        .iter()
                        .rev()
                        .find(|m| m.role != "user")
                        .map(|m| m.content.clone())
                })
        });

        div()
            .w(px(340.))
            .h_full()
            .flex_none()
            .bg(rgb(t.plate))
            .border_l(px(1.))
            .border_color(rgb(t.line_shell))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .h(px(36.))
                    .flex_none()
                    .px(px(12.))
                    .border_b(px(1.))
                    .border_color(rgb(t.line_shell))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(ui::label("AGENT 执行路径"))
                    .child(
                        quiet("close-cli-rail", "×").on_click(cx.listener(|this, _, _, cx| {
                            this.duplex_rail_open = false;
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .id("duplex-rail-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .when_some(latest_trace, |col, trace| col.child(trace))
                    .when_some(session_id, |col, sid| {
                        col.children(
                            self.interactions
                                .iter()
                                .filter(|a| a.session_id == sid)
                                .map(|a| self.interaction_card(a, cx)),
                        )
                    })
                    .when_some(latest_text, |col, text| {
                        col.child(
                            div()
                                .text_size(px(13.))
                                .line_height(px(20.))
                                .text_color(rgb(t.ink))
                                .child(text),
                        )
                    })
                    .when(
                        session.is_none()
                            || (latest_turn.is_none() && self.interactions.is_empty()),
                        |col| {
                            col.child(ui::muted(
                                "在下方输入指令，此处将按 CLI 执行树实时显示每一步工具调用。",
                            ))
                        },
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .p(px(10.))
                    .border_t(px(1.))
                    .border_color(rgb(t.line_shell))
                    .child(self.omnibar(session_id, running, cx)),
            )
    }
}

fn section(title: &'static str) -> Div {
    div().flex().flex_col().flex_none().gap(px(2.)).child(
        div()
            .h(px(22.))
            .flex()
            .items_center()
            .pl(px(8.))
            .child(ui::label(title)),
    )
}

/// Quiet navigation text inside the sidebar: ink-2, darker on hover, ends with ›.
fn quiet(id: impl Into<gpui::ElementId>, text: &'static str) -> Stateful<Div> {
    let t = ui::t();
    div()
        .id(id)
        .flex_none()
        .text_size(px(13.))
        .line_height(px(24.))
        .text_color(rgb(t.ink_2))
        .cursor_pointer()
        .hover(|style| style.text_color(rgb(t.ink)))
        .child(text)
}

fn quota_bar(
    windows: &[QuotaWindow],
    updated: Option<chrono::DateTime<chrono::Local>>,
    empty_label: &'static str,
    error: Option<&str>,
) -> impl IntoElement {
    let t = ui::t();
    div()
        .flex()
        .flex_wrap()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .children(windows.iter().map(|quota| {
            let reset = quota
                .resets_at
                .and_then(|time| i64::try_from(time).ok())
                .and_then(|time| chrono::DateTime::from_timestamp(time, 0))
                .map(|time| {
                    format!(
                        "{} 重置",
                        time.with_timezone(&chrono::Local).format("%m-%d %H:%M")
                    )
                })
                .unwrap_or_default();
            ui::screen()
                .when(quota.used_percent >= 95., |cell| {
                    cell.text_color(rgb(t.status_error))
                })
                .child(quota.label())
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .child(format!("{:.0}%", quota.used_percent)),
                )
                .child(reset)
        }))
        .when(windows.is_empty(), |row| row.child(ui::muted(empty_label)))
        .when_some(updated, |row, update| {
            row.child(ui::mono(format!("更新于 {}", update.format("%H:%M"))))
        })
        .when_some(error, |row, error| row.child(ui::error(error.to_owned())))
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
        let session = self.session.as_ref().map(|state| &state.session);
        let selected = self.selected_session;
        let showing_secondary_surface = self.canvas_open
            || self.active_terminal.is_some()
            || self.settings_open
            || self.builtin_open.is_some()
            || self.extension.is_some()
            || self.plugins_open
            || self.project_view.is_some();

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

        if self.canvas_open {
            panel = panel.child(self.canvas_stage.clone());
        } else if let Some((id, terminal)) = self
            .active_terminal
            .as_ref()
            .and_then(|id| self.terminal_views.get(id).map(|terminal| (id, terminal)))
        {
            let id = id.clone();
            let title = self
                .terminals
                .iter()
                .find(|terminal| terminal.id == id)
                .map(|terminal| terminal.title.clone())
                .unwrap_or_else(|| "终端".into());
            let active_program = self
                .terminals
                .iter()
                .find(|terminal| Some(&terminal.id) == self.active_terminal.as_ref())
                .map(|terminal| terminal.program);
            let mut body = div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(px(12.))
                .px(px(24.))
                .py(px(20.))
                .child(terminal.view.clone());
            if active_program == Some(TerminalProgram::Codex) {
                body = body.child(quota_bar(
                    &self.codex_windows,
                    self.codex_quota_updated,
                    "暂无 Codex 额度数据",
                    self.codex_quota_error.as_deref(),
                ));
            }
            if active_program == Some(TerminalProgram::Claude) {
                let windows = self
                    .claude_quota
                    .as_ref()
                    .map_or(&[][..], |quota| quota.windows.as_slice());
                let updated = self
                    .claude_quota
                    .as_ref()
                    .and_then(|quota| i64::try_from(quota.updated_at).ok())
                    .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
                    .map(|time| time.with_timezone(&chrono::Local));
                body = body.child(quota_bar(windows, updated, "暂无 Claude 额度数据", None));
            }
            panel = panel
                .child(
                    ui::view_header()
                        .child(div().flex_1().min_w_0().child(ui::heading(title)))
                        .child(ui::key("close-terminal", "关闭终端").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.close_terminal(id.clone(), cx);
                            },
                        ))),
                )
                .child(body);
        } else if self.settings_open {
            if let Some(settings) = &self.settings_editor {
                panel = panel.child(settings.clone());
            }
        } else if let Some(plugin) = self.builtin_open {
            let (plugin_id, view): (&'static str, Option<gpui::AnyView>) = match plugin {
                BuiltinPlugin::Journal => (
                    crate::journal::PLUGIN_ID,
                    self.journal.clone().map(Into::into),
                ),
                BuiltinPlugin::Writer => (crate::writer::ID, self.writer.clone().map(Into::into)),
                BuiltinPlugin::Timeline => {
                    (crate::timeline::ID, self.timeline.clone().map(Into::into))
                }
                BuiltinPlugin::ShortDrama => (
                    crate::short_drama::ID,
                    self.short_drama.clone().map(Into::into),
                ),
            };
            panel = panel
                .child(
                    studio_sovereignty_strip(plugin_id, false).child(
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
        } else if let Some(extension) = &self.extension {
            panel = panel.child(extension.clone());
        } else if self.plugins_open {
            panel = panel.child(self.plugin_list(cx));
        } else if let Some(view) = &self.project_view {
            panel = panel.child(view.clone());
        } else {
            match session {
                Some(session) => {
                    let session_id = session.id;
                    let runtime = self.snapshot.as_ref().unwrap();
                    let branch = session
                        .project_id
                        .as_deref()
                        .zip(session.checkout_id.as_deref())
                        .and_then(|(project_id, checkout_id)| {
                            runtime
                                .workspace
                                .projects
                                .iter()
                                .find(|project| project.id == project_id)
                                .and_then(|project| {
                                    project
                                        .checkouts
                                        .iter()
                                        .find(|checkout| checkout.id == checkout_id)
                                })
                        })
                        .map(|checkout| checkout.branch.clone());
                    let selected_harness = session
                        .harness_id
                        .as_deref()
                        .unwrap_or(&runtime.settings.effective.default_harness_id);
                    // The agent picker may need more room than the header has (e.g. with the
                    // task inbox open): let it shrink and wrap instead of clipping.
                    let harnesses = ui::track().flex_shrink(1.).flex_wrap().min_w_0().children(
                        runtime
                            .settings
                            .effective
                            .harnesses
                            .iter()
                            .filter(|harness| harness.enabled)
                            .map(|harness| {
                                let id = harness.id.clone();
                                ui::segment(
                                    SharedString::from(format!("harness:{id}")),
                                    harness.name.clone(),
                                    id == selected_harness,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.change("set_session_runtime", json!({"input": {
                                        "sessionId": session_id, "harnessId": id, "persistAsDefault": false,
                                    }}), cx)
                                }))
                            }),
                    );
                    // Opening a session lands on its latest message; afterwards the thread keeps
                    // following new output until the reader scrolls up, and picks it up again
                    // once they scroll back to the bottom.
                    if self.thread_session != Some(session_id) {
                        self.thread_session = Some(session_id);
                        self.thread_follow = true;
                    } else if std::mem::take(&mut self.thread_scrolled) {
                        let offset = self.thread_scroll.offset().y;
                        let bottom = self.thread_scroll.max_offset().y;
                        self.thread_follow = -offset >= bottom - px(8.);
                    }
                    if self.thread_follow {
                        self.thread_scroll.scroll_to_bottom();
                    }
                    let acp_starts = session
                        .turns
                        .iter()
                        .filter_map(|turn| turn.acp_session_start.map(|start| (turn.id, start)))
                        .collect::<HashMap<_, _>>();
                    let turns_by_id: HashMap<u64, &Turn> =
                        session.turns.iter().map(|turn| (turn.id, turn)).collect();
                    let mut rendered_turns: HashSet<u64> = HashSet::new();

                    let mut stream = div()
                        .w_full()
                        .max_w(px(740.))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .gap(px(18.));

                    for message in &session.messages {
                        if message.role == "user" {
                            stream = stream.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(ui::label("you"))
                                            .when_some(
                                                message.turn_id.and_then(|id| acp_starts.get(&id)),
                                                |row, start| row.child(ui::label(start.label())),
                                            ),
                                    )
                                    .child(ui::bubble(message.content.clone())),
                            );
                            // Render this turn's full native CLI execution path directly beneath the prompt.
                            if let Some(tid) = message.turn_id {
                                if let Some(turn) = turns_by_id.get(&tid) {
                                    rendered_turns.insert(tid);
                                    if let Some(trace) =
                                        self.render_turn_trace(session_id, turn, cx)
                                    {
                                        stream = stream.child(trace);
                                    }
                                    if !turn.partial_response.is_empty()
                                        && matches!(
                                            turn.status.as_str(),
                                            "running" | "queued" | "waiting_async_tool"
                                        )
                                    {
                                        stream = stream.child(
                                            div()
                                                .text_size(px(14.))
                                                .line_height(px(23.))
                                                .text_color(rgb(t.ink))
                                                .child(turn.partial_response.clone()),
                                        );
                                    }
                                }
                            }
                        } else {
                            if let Some(tid) = message.turn_id {
                                if !rendered_turns.contains(&tid) {
                                    if let Some(turn) = turns_by_id.get(&tid) {
                                        rendered_turns.insert(tid);
                                        if let Some(trace) =
                                            self.render_turn_trace(session_id, turn, cx)
                                        {
                                            stream = stream.child(trace);
                                        }
                                    }
                                }
                            }
                            stream = stream.child(
                                div()
                                    .text_size(px(14.))
                                    .line_height(px(23.))
                                    .text_color(rgb(t.ink))
                                    .child(message.content.clone()),
                            );
                        }
                    }

                    // Any active/orphan turns whose user message hasn't been appended yet.
                    for turn in &session.turns {
                        if rendered_turns.contains(&turn.id) {
                            continue;
                        }
                        if !turn.prompt.is_empty() {
                            stream = stream.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(ui::label("you"))
                                    .child(ui::bubble(turn.prompt.clone())),
                            );
                        }
                        if let Some(trace) = self.render_turn_trace(session_id, turn, cx) {
                            stream = stream.child(trace);
                        }
                        if !turn.partial_response.is_empty() {
                            stream = stream.child(
                                div()
                                    .text_size(px(14.))
                                    .line_height(px(23.))
                                    .text_color(rgb(t.ink))
                                    .child(turn.partial_response.clone()),
                            );
                        }
                    }

                    stream = stream.children(
                        self.interactions
                            .iter()
                            .filter(|approval| approval.session_id == session_id)
                            .map(|approval| self.interaction_card(approval, cx)),
                    );

                    let thread = div()
                        .id(("chat", session.id))
                        .track_scroll(&self.thread_scroll)
                        .on_scroll(cx.listener(|this, _, _, cx| {
                            this.thread_scrolled = true;
                            cx.notify();
                        }))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .px(px(24.))
                        .py(px(18.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(stream);
                    panel = panel
                        .child(
                            ui::view_header()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(ui::heading(session.title.clone())),
                                )
                                .when_some(branch, |header, branch| header.child(ui::mono(branch)))
                                .child(harnesses)
                                .when_some(session.model.clone(), |header, model| {
                                    header.child(ui::mono(model))
                                }),
                        )
                        .child(thread)
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .justify_center()
                                .px(px(24.))
                                .py(px(10.))
                                .border_t(px(1.))
                                .border_color(rgb(t.line_shell))
                                .child(div().w_full().max_w(px(740.)).child(self.omnibar(
                                    Some(session_id),
                                    session.has_running_turn,
                                    cx,
                                ))),
                        );
                }
                None => {
                    let mut empty = div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(16.));
                    if self.loading {
                        empty = empty.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(ui::led_breathing("connecting"))
                                .child(ui::label("CONNECTING")),
                        );
                    } else if self.snapshot.is_some() {
                        empty = empty.child(ui::muted("还没有打开的会话")).child(
                            ui::dyed("empty-new-session", "新会话")
                                .h(px(30.))
                                .px(px(14.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.new_session(None, cx);
                                })),
                        );
                    } else if self.workspace.is_none() {
                        empty = empty.child(ui::muted("还没有打开工作区")).child(
                            ui::dyed("empty-open-workspace", "打开工作区")
                                .h(px(30.))
                                .px(px(14.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.choose_directory(false, cx);
                                })),
                        );
                    }
                    panel = panel.child(empty);
                }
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
