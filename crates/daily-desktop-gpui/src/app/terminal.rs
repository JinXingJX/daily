use super::chrome::quiet;
use super::{ActiveSurface, Daily};
use crate::codex::{self, QuotaWindow};
use crate::sidecar::{WorkspaceProcess, WorkspaceRuntimes};
use crate::terminal::{
    ClaudeQuota, SavedTerminal, TerminalHistory, TerminalOutput, TerminalProgram, TerminalSession,
    TerminalView,
};
use crate::ui;
use daily_app_protocol::events::EVENT_TERMINAL_CHANGED;
use gpui::{div, prelude::*, px, rgb, Context, Div, Entity, FontWeight, SharedString, Task};
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio::sync::broadcast;

pub(super) struct OpenTerminal {
    pub(super) view: Entity<TerminalView>,
    pub(super) newest: u64,
    pub(super) restoring: bool,
    pub(super) observer: Option<Task<()>>,
}

impl Daily {
    pub(super) fn connect_terminals(&mut self, cx: &mut Context<Self>) {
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
            let result = start
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let Ok(Some((mut events, mut failure))) = view.update(cx, |this, cx| {
                if this.generation != generation {
                    return None;
                }
                match result {
                    Ok(client) => {
                        let events = client.events();
                        let failure = client.failure();
                        this.terminal_connection = Some(client);
                        this.list_terminals(cx);
                        this.list_saved_terminals(cx);
                        Some((events, failure))
                    }
                    Err(error) => {
                        this.terminal_error = Some(error);
                        cx.notify();
                        None
                    }
                }
            }) else {
                return;
            };
            loop {
                if let Some(error) = failure.borrow_and_update().clone() {
                    let _ = view.update(cx, |this, cx| {
                        this.terminal_connection = None;
                        this.terminal_views.clear();
                        this.terminals.clear();
                        if this.surface.active_terminal_id().is_some() {
                            this.set_surface(ActiveSurface::Chat, cx);
                        }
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
                        }).is_err() {
                            break;
                        }
                    }
                    changed = failure.changed() => {
                        if changed.is_err() {
                            break;
                        }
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
        cx.spawn(async move |view, cx| match request.await {
            Ok(Ok(saved)) => {
                let _ = view.update(cx, |this, cx| {
                    if generation == this.generation {
                        this.saved_terminals = saved;
                        cx.notify();
                    }
                });
            }
            Ok(Err(error)) => {
                crate::log::warn("terminal", "terminal_saved_sessions failed", error);
            }
            Err(error) => {
                crate::log::warn("terminal", "list_saved_terminals task failed", error);
            }
        })
        .detach();
    }

    pub(super) fn start_terminal(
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
                        "projectId": project,
                        "cwd": cwd,
                        "program": program,
                        "cols": 100,
                        "rows": 28,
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

    pub(super) fn open_terminal(&mut self, id: &str, cx: &mut Context<Self>) {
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
        let switching = self.surface.active_terminal_id() != Some(id);
        let watch_claude = switching
            && self
                .terminals
                .iter()
                .any(|terminal| terminal.id == id && terminal.program == TerminalProgram::Claude);
        if switching {
            self.claude_quota_task = None;
            self.claude_quota = None;
        }
        self.error = None;
        self.set_surface(ActiveSurface::Terminal(id.into()), cx);
        if watch_claude {
            self.watch_claude_quota(id.to_owned(), cx);
        }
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
                        let result = client
                            .call::<Option<ClaudeQuota>>(
                                "terminal_claude_quota",
                                json!({ "input": { "id": id } }),
                            )
                            .await;
                        if updates.send(result).await.is_err() {
                            break;
                        }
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
                        if this.surface.active_terminal_id() == Some(id.as_str()) {
                            this.set_surface(ActiveSurface::Chat, cx);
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

    pub(super) fn load_codex_history(
        &mut self,
        project_id: String,
        cwd: String,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn saved_terminal_button(
        &self,
        saved: &SavedTerminal,
        cx: &Context<Self>,
    ) -> impl IntoElement {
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

    pub(super) fn terminal_actions(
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

    pub(super) fn render_terminal_panel(&self, panel: Div, id: &str, cx: &Context<Self>) -> Div {
        let Some(terminal) = self.terminal_views.get(id) else {
            return panel;
        };
        let id_owned = id.to_owned();
        let title = self
            .terminals
            .iter()
            .find(|terminal| terminal.id == id)
            .map(|terminal| terminal.title.clone())
            .unwrap_or_else(|| "终端".into());
        let active_program = self
            .terminals
            .iter()
            .find(|terminal| terminal.id == id)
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
        panel
            .child(
                ui::view_header()
                    .child(div().flex_1().min_w_0().child(ui::heading(title)))
                    .child(ui::key("close-terminal", "关闭终端").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.close_terminal(id_owned.clone(), cx);
                        },
                    ))),
            )
            .child(body)
    }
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
