use super::chrome::quiet;
use super::Daily;
use crate::execution_trace::{
    active_watched_file, build_trace_steps, render_detail_block, status_glyph, turn_summary_meta,
    TraceKind,
};
use crate::workspace::{
    accept_snapshot, DeltaOutcome, Interaction, SessionSnapshot, SessionUpdate, Snapshot, Turn,
};
use crate::{theme, ui};
use gpui::{div, prelude::*, px, rgb, Context, Div, FontWeight, SharedString};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use tokio::sync::broadcast;

impl Daily {
    pub(super) fn select_session(&mut self, session_id: Option<u64>, cx: &mut Context<Self>) {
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

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn sync_optical_rail(&mut self, cx: &mut Context<Self>) {
        let hint = active_watched_file(
            self.session
                .as_ref()
                .and_then(|state| state.session.turns.last()),
        );
        if let Some(project_view) = self.surface.project_view() {
            project_view.update(cx, |view, cx| view.set_agent_watching(hint.clone(), cx));
        }
        self.canvas_stage.update(cx, |stage, cx| {
            stage.sync_agent_state(hint, cx);
        });
    }

    pub(super) fn attach_ref(&mut self, reference: String, cx: &mut Context<Self>) {
        if !reference.trim().is_empty() && !self.attached_refs.contains(&reference) {
            self.attached_refs.push(reference);
            cx.notify();
        }
    }

    pub(super) fn new_session(&mut self, project_id: Option<String>, cx: &mut Context<Self>) {
        self.new_session_in_checkout(project_id, None, cx);
    }

    pub(super) fn new_session_in_checkout(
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
        self.show_chat(cx);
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

    pub(super) fn change(&mut self, method: &'static str, params: Value, cx: &mut Context<Self>) {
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

    fn continue_turn(&mut self, session_id: u64, turn_id: u64, cx: &mut Context<Self>) {
        self.change(
            "continue_session_turn",
            json!({ "input": { "sessionId": session_id, "turnId": turn_id } }),
            cx,
        );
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
            client
                .call::<Value>(
                    "harness_respond_interaction",
                    json!({"input": {
                        "requestId": request_id,
                        "optionId": option_id,
                        "cancelled": option_id.is_none(),
                    }}),
                )
                .await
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
            .surface
            .project_view()
            .and_then(|view| view.read(cx).current_file_path())
            .map(|p| format!("#{p}"))
            .or_else(|| {
                self.surface
                    .active_builtin()
                    .map(|plugin| plugin.context_token().to_owned())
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
    pub(super) fn docked_duplex_rail(&self, cx: &Context<Self>) -> impl IntoElement {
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

    pub(super) fn render_chat_panel(&mut self, panel: Div, cx: &mut Context<Self>) -> Div {
        let t = ui::t();
        let Some((session, runtime)) = self
            .session
            .as_ref()
            .map(|state| &state.session)
            .zip(self.snapshot.as_ref())
        else {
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
            return panel.child(empty);
        };

        let session_id = session.id;
        let session_title = session.title.clone();
        let session_model = session.model.clone();
        let session_running = session.has_running_turn;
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
                        this.change(
                            "set_session_runtime",
                            json!({"input": {
                                "sessionId": session_id,
                                "harnessId": id,
                                "persistAsDefault": false,
                            }}),
                            cx,
                        )
                    }))
                }),
        );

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
                if let Some(tid) = message.turn_id {
                    if let Some(turn) = turns_by_id.get(&tid) {
                        rendered_turns.insert(tid);
                        if let Some(trace) = self.render_turn_trace(session_id, turn, cx) {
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
                            if let Some(trace) = self.render_turn_trace(session_id, turn, cx) {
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

        // Opening a session lands on its latest message; afterwards the thread keeps following
        // new output until the reader scrolls up, and picks it up again at the bottom.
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

        let thread = div()
            .id(("chat", session_id))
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

        panel
            .child(
                ui::view_header()
                    .child(div().flex_1().min_w_0().child(ui::heading(session_title)))
                    .when_some(branch, |header, branch| header.child(ui::mono(branch)))
                    .child(harnesses)
                    .when_some(session_model, |header, model| header.child(ui::mono(model))),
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
                        session_running,
                        cx,
                    ))),
            )
    }
}
