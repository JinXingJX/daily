use super::{ActiveSurface, Daily};
use crate::canvas::board_model::BoardNodeKind;
use crate::canvas::stage::PinSpec;
use crate::execution_trace::active_watched_file;
use crate::plugin_registry::{plugin_cat, BuiltinPlugin};
use crate::project::ProjectViewEvent;
use crate::ui;
use gpui::{
    div, prelude::*, px, rgb, AnyView, Context, FontWeight, PathPromptOptions, SharedString,
};
use serde_json::json;

impl Daily {
    pub(super) fn open_settings(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.connection.clone() else {
            return;
        };
        if let Some(editor) = &self.settings_editor {
            editor.update(cx, |editor, cx| editor.refresh_from_host(cx));
        } else {
            self.settings_editor = Some(cx.new(|cx| {
                crate::settings::SettingsEditor::new(client, self.background.clone(), cx)
            }));
        }
        self.set_surface(ActiveSurface::Settings, cx);
    }

    pub(super) fn open_plugins_directory(&mut self, cx: &mut Context<Self>) {
        self.set_surface(ActiveSurface::Plugins, cx);
    }

    pub(super) fn inspect_project(
        &mut self,
        name: String,
        scope: crate::project::ProjectScope,
        changes: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.connection.clone() else {
            return;
        };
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
        self.set_surface(ActiveSurface::Project(project_view.clone()), cx);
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
    }

    pub(super) fn inspect_workspace_path(&mut self, path: String, cx: &mut Context<Self>) {
        if let Some(project_view) = self.surface.project_view().cloned() {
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
        if let Some(project_view) = self.surface.project_view().cloned() {
            project_view.update(cx, |view, cx| view.open_file(path, cx));
        }
    }

    pub(super) fn open_builtin(&mut self, plugin: BuiltinPlugin, cx: &mut Context<Self>) {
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
                    let host = crate::plugin_host::PluginHost::new(client, plugin.id());
                    cx.new(|cx| crate::journal::Journal::new(host, workspace, background, cx))
                });
            }
            BuiltinPlugin::Writer => {
                self.writer.get_or_insert_with(|| {
                    let host = crate::plugin_host::PluginHost::new(client, plugin.id());
                    cx.new(|cx| crate::writer::Writer::new(host, background, cx))
                });
            }
            BuiltinPlugin::Timeline => {
                let timeline = self.timeline.get_or_insert_with(|| {
                    let host = crate::plugin_host::PluginHost::new(client, plugin.id());
                    cx.new(|cx| crate::timeline::Timeline::new(host, background, cx))
                });
                timeline.update(cx, |timeline, cx| timeline.refresh(cx));
            }
            BuiltinPlugin::ShortDrama => {
                self.short_drama.get_or_insert_with(|| {
                    let host = crate::plugin_host::PluginHost::new(client, plugin.id());
                    cx.new(|cx| crate::short_drama::ShortDrama::new(host, background, cx))
                });
            }
        }
        self.set_surface(ActiveSurface::Builtin(plugin), cx);
    }

    pub(super) fn active_plugin_busy(&self, plugin: BuiltinPlugin, cx: &gpui::App) -> bool {
        match plugin {
            BuiltinPlugin::Journal => self
                .journal
                .as_ref()
                .is_some_and(|view| view.read(cx).is_busy()),
            BuiltinPlugin::Writer => self
                .writer
                .as_ref()
                .is_some_and(|view| view.read(cx).is_busy()),
            BuiltinPlugin::Timeline => self
                .timeline
                .as_ref()
                .is_some_and(|view| view.read(cx).is_busy()),
            BuiltinPlugin::ShortDrama => self
                .short_drama
                .as_ref()
                .is_some_and(|view| view.read(cx).is_busy()),
        }
    }

    pub(super) fn builtin_view(&self, plugin: BuiltinPlugin) -> Option<AnyView> {
        match plugin {
            BuiltinPlugin::Journal => self.journal.clone().map(Into::into),
            BuiltinPlugin::Writer => self.writer.clone().map(Into::into),
            BuiltinPlugin::Timeline => self.timeline.clone().map(Into::into),
            BuiltinPlugin::ShortDrama => self.short_drama.clone().map(Into::into),
        }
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
        let extension = cx.new(|cx| {
            crate::extension::Extension::new(client, self.background.clone(), id, view, name, cx)
        });
        self.set_surface(ActiveSurface::Extension(extension), cx);
    }

    pub(super) fn plugin_list(&self, cx: &Context<Self>) -> impl IntoElement {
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
                let tool_count = plugin.contributes.tools.len();
                let skill_count = plugin.contributes.skills.len();
                let prompt_count = plugin.contributes.prompts.len();
                let kind = if native {
                    if tool_count > 0 || skill_count > 0 {
                        format!("原生扩展 · {tool_count} 工具 · {skill_count} 技能")
                    } else {
                        "原生扩展".into()
                    }
                } else if builtin.is_some() || plugin.built_in {
                    if tool_count > 0 || skill_count > 0 {
                        format!(
                            "内置原生工作台 · {tool_count} 工具 · {skill_count} 技能 · {prompt_count} 模板"
                        )
                    } else {
                        "内置插件".into()
                    }
                } else {
                    "插件 · 待移植".into()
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
                        .child(ui::cat_square(plugin_cat(&plugin.identifier), 12.))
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
}
