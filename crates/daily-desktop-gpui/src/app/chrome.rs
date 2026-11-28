use super::Daily;
use crate::canvas::board_model::DEFAULT_BOARD_ID;
use crate::plugin_registry::{plugin_cat, BuiltinPlugin};
use crate::terminal::{SavedTerminal, TerminalProgram, TerminalStatus};
use crate::workspace::Node;
use crate::{theme, ui};
use gpui::{div, prelude::*, px, rgb, Context, Div, ElementId, FontWeight, SharedString, Stateful};
use serde_json::json;

impl Daily {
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
                    this.show_chat(cx);
                    this.select_session(Some(session_id), cx);
                }
            }))
    }

    pub(super) fn sidebar(&self, selected: Option<u64>, cx: &Context<Self>) -> impl IntoElement {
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
                    let is_current = self.surface.is_canvas() && active_board_id == id;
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
                            this.show_chat(cx);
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
                            self.surface.active_terminal_id() == Some(&terminal.id),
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
                                    this.open_plugins_directory(cx);
                                },
                            ))),
                    )
                    .children(spaces.into_iter().map(|(builtin, plugin)| {
                        ui::nav_row(
                            SharedString::from(format!("space-{}", plugin.identifier)),
                            self.surface.active_builtin() == Some(builtin),
                        )
                        .child(ui::cat_square(plugin_cat(&plugin.identifier), 8.))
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
    pub(super) fn perimeter_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let workspace_name = self
            .workspace
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or_else(|| "未打开".into(), |n| n.to_string_lossy().to_string());

        let is_canvas_mode = self.surface.is_canvas();
        let is_file_mode = self.surface.is_file_mode();
        let is_plugin_mode = self.surface.is_plugin_mode();
        let is_chat_mode = self.surface.is_chat();
        let has_first_project = self
            .snapshot
            .as_ref()
            .is_some_and(|s| !s.workspace.projects.is_empty());

        let running = self
            .session
            .as_ref()
            .is_some_and(|s| s.session.has_running_turn);
        let (status_word, status_color) = if !self.interactions.is_empty() {
            ("需要确认", t.gate_cutaway)
        } else if running {
            ("运行中", t.loom_active)
        } else if self.loading {
            ("连接中", t.status_pending)
        } else if self.connection.is_some() {
            ("就绪", t.status_online)
        } else {
            ("离线", t.status_idle)
        };

        div()
            .h(px(36.))
            .w_full()
            .flex_none()
            .px(px(12.))
            .bg(rgb(t.shell))
            .border_b(px(1.))
            .border_color(rgb(t.line_shell))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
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
                                this.persist_preferences(cx);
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
                                this.show_chat(cx);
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
                                if !this.surface.is_plugin_mode() {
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
                                        this.open_plugins_directory(cx);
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

/// Quiet navigation text inside the sidebar: ink-2, darker on hover.
pub(super) fn quiet(id: impl Into<ElementId>, text: &'static str) -> Stateful<Div> {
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
