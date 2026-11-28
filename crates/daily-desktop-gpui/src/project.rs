use crate::sidecar::Sidecar;
use crate::{theme, ui};
use gpui::{div, prelude::*, px, rgb, ClickEvent, Context, EventEmitter, FontWeight, SharedString, Window};
use serde::Deserialize;
use serde_json::json;
use tokio::runtime::Handle;

#[derive(Clone, Debug)]
pub enum ProjectViewEvent {
    AttachReference(String),
    PinFileToBoard { path: String, snippet: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Folder {
    relative_path: String,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    name: String,
    relative_path: String,
    is_dir: bool,
}

#[derive(Deserialize)]
struct File {
    path: String,
    content: String,
    truncated: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Changes {
    is_repo: bool,
    branch: Option<String>,
    files: Vec<Change>,
    diff: String,
    truncated: bool,
}

#[derive(Deserialize)]
struct Change {
    path: String,
    status: String,
    staged: bool,
}

enum Page {
    Folder(Folder),
    File(File),
    Changes(Changes),
}

#[derive(Clone)]
pub struct ProjectScope {
    pub project_id: String,
    pub checkout_id: Option<String>,
}

pub struct ProjectView {
    name: String,
    scope: ProjectScope,
    client: Sidecar,
    background: Handle,
    page: Option<Page>,
    error: Option<String>,
    revision: usize,
    agent_watching: Option<String>,
}

impl EventEmitter<ProjectViewEvent> for ProjectView {}

impl ProjectView {
    pub fn new(
        name: String,
        scope: ProjectScope,
        client: Sidecar,
        background: Handle,
        show_changes: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            name,
            scope,
            client,
            background,
            page: None,
            error: None,
            revision: 0,
            agent_watching: None,
        };
        view.navigate(String::new(), true, show_changes, cx);
        view
    }

    pub fn set_agent_watching(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if self.agent_watching != path {
            self.agent_watching = path;
            cx.notify();
        }
    }

    pub fn open_file(&mut self, path: String, cx: &mut Context<Self>) {
        self.navigate(path, false, false, cx);
    }

    pub fn current_file_path(&self) -> Option<String> {
        match &self.page {
            Some(Page::File(file)) => Some(file.path.clone()),
            _ => None,
        }
    }

    fn navigate(&mut self, path: String, is_dir: bool, changes: bool, cx: &mut Context<Self>) {
        self.revision += 1;
        self.error = None;
        let revision = self.revision;
        let client = self.client.clone();
        let scope = self.scope.clone();
        let request = self.background.spawn(async move {
            let params = json!({ "input": { "projectId": scope.project_id, "checkoutId": scope.checkout_id, "path": path } });
            if changes {
                client
                    .call("project_git_changes", params)
                    .await
                    .map(Page::Changes)
            } else if is_dir {
                client
                    .call("project_list_files", params)
                    .await
                    .map(Page::Folder)
            } else {
                client
                    .call("project_read_file", params)
                    .await
                    .map(Page::File)
            }
        });
        cx.spawn(async move |view, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |view, cx| {
                if revision != view.revision {
                    return;
                }
                match result {
                    Ok(page) => view.page = Some(page),
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn link(
    id: impl Into<gpui::ElementId>,
    text: impl Into<SharedString>,
    click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    ui::nav_row(id, false)
        .child(div().flex_1().min_w_0().truncate().child(text.into()))
        .on_click(click)
}

impl Render for ProjectView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let changes_tab = matches!(self.page, Some(Page::Changes(_)));
        let header = ui::view_header()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(ui::heading(self.name.clone())),
            )
            .child(
                ui::track()
                    .child(ui::segment("project-files", "文件", !changes_tab).on_click(
                        cx.listener(|this, _, _, cx| this.navigate(String::new(), true, false, cx)),
                    ))
                    .child(
                        ui::segment("project-changes", "Git 变更", changes_tab).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.navigate(String::new(), true, true, cx)
                            }),
                        ),
                    ),
            );
        let mut content = div()
            .id("project-content")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .px(px(24.))
            .py(px(20.))
            .overflow_y_scroll();
        if let Some(error) = &self.error {
            content = content.child(ui::error(error.clone()));
        }
        match &self.page {
            Some(Page::Folder(folder)) => {
                content = content.child(
                    div()
                        .pb(px(8.))
                        .child(ui::mono(format!("/{}", folder.relative_path))),
                );
                if !folder.relative_path.is_empty() {
                    let path = folder
                        .relative_path
                        .rsplit_once('/')
                        .map_or(String::new(), |(parent, _)| parent.into());
                    content = content.child(link(
                        "parent-folder",
                        "‹ 上一级",
                        cx.listener(move |this, _, _, cx| {
                            this.navigate(path.clone(), true, false, cx)
                        }),
                    ));
                }
                for entry in &folder.entries {
                    let path = entry.relative_path.clone();
                    let is_dir = entry.is_dir;
                    content = content.child(link(
                        SharedString::from(entry.relative_path.clone()),
                        format!("{}{}", entry.name, if is_dir { " /" } else { "" }),
                        cx.listener(move |this, _, _, cx| {
                            this.navigate(path.clone(), is_dir, false, cx)
                        }),
                    ));
                }
                if folder.entries.is_empty() {
                    content = content.child(ui::empty("目录为空"));
                }
            }
            Some(Page::File(file)) => {
                let parent = file
                    .path
                    .rsplit_once('/')
                    .map_or(String::new(), |(parent, _)| parent.into());
                let file_ref = file.path.clone();
                let pin_path = file.path.clone();
                let pin_snippet: String = file.content.lines().take(5).collect::<Vec<_>>().join("\n");
                let watched = self.agent_watching.as_deref().is_some_and(|hint| {
                    file.path == hint
                        || file.path.ends_with(hint)
                        || hint.ends_with(&file.path)
                });
                content = content
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(link(
                                "file-parent",
                                "‹ 返回目录",
                                cx.listener(move |this, _, _, cx| {
                                    this.navigate(parent.clone(), true, false, cx)
                                }),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        ui::key("pin-file-board", "+ 置入画板")
                                            .h(px(32.))
                                            .px(px(12.))
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(ProjectViewEvent::PinFileToBoard {
                                                    path: pin_path.clone(),
                                                    snippet: pin_snippet.clone(),
                                                });
                                            })),
                                    )
                                    .child(
                                        ui::key("attach-file-ref", "+ 引用到指令台")
                                            .h(px(32.))
                                            .px(px(12.))
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(ProjectViewEvent::AttachReference(format!(
                                                    "#{}",
                                                    file_ref
                                                )));
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .py(px(6.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(ui::mono(file.path.clone()))
                            .when(watched, |bar| {
                                bar.child(ui::status("AGENT READING", t.loom_active))
                            }),
                    )
                    .child(code_preview(&file.content, file.truncated, false, watched));
            }
            Some(Page::Changes(changes)) => {
                if changes.is_repo {
                    content = content
                        .child(
                            div().flex().pb(px(8.)).child(
                                ui::screen().child(
                                    changes
                                        .branch
                                        .clone()
                                        .unwrap_or_else(|| "分离的 HEAD".into()),
                                ),
                            ),
                        )
                        .children(changes.files.iter().map(|change| {
                            let path_for_open = change.path.clone();
                            div()
                                .id(SharedString::from(format!("diff-file-{}", change.path)))
                                .flex()
                                .items_center()
                                .gap(px(12.))
                                .px(px(12.))
                                .py(px(2.))
                                .rounded(px(8.))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(t.well)))
                                .font_family(theme::MONO)
                                .text_size(px(12.))
                                .line_height(px(24.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_file(path_for_open.clone(), cx);
                                }))
                                .child(
                                    div()
                                        .w(px(24.))
                                        .flex_none()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(t.ink_2))
                                        .child(change.status.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(change.path.clone()),
                                )
                                .when(change.staged, |row| {
                                    row.child(ui::status("STAGED", t.status_online))
                                })
                        }))
                        .child(
                            div()
                                .pt(px(8.))
                                .child(code_preview(&changes.diff, changes.truncated, true, false)),
                        );
                    if changes.files.is_empty() {
                        content = content.child(ui::empty("工作区无变更"));
                    }
                } else {
                    content = content.child(ui::empty("此目录不是 Git 仓库"));
                }
            }
            None if self.error.is_none() => {
                content = content.child(ui::working("project-loading", "LOADING"))
            }
            None => {}
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .child(content)
    }
}

fn code_preview(text: &str, truncated: bool, is_diff: bool, agent_watching: bool) -> impl IntoElement {
    let t = ui::t();
    let mut rows = div()
        .p(px(10.))
        .rounded(px(4.))
        .bg(rgb(t.well))
        .border_1()
        .border_color(if agent_watching {
            theme::color(t.loom_active)
        } else {
            theme::color(t.line_shell)
        })
        .font_family(theme::MONO)
        .text_size(px(12.))
        .line_height(px(19.))
        .flex()
        .flex_col();

    for (idx, line) in text.lines().take(600).enumerate() {
        let (row_bg, text_color) = if is_diff {
            if line.starts_with('+') && !line.starts_with("+++") {
                (Some(rgb(t.tint_verdigris)), rgb(t.datum_verdigris))
            } else if line.starts_with('-') && !line.starts_with("---") {
                (Some(rgb(t.tint_rose)), rgb(t.ghost_rose))
            } else if line.starts_with("@@") {
                (Some(rgb(t.tint_loom)), rgb(t.loom_active))
            } else {
                (None, rgb(t.ink))
            }
        } else {
            (None, rgb(t.ink))
        };

        rows = rows.child(
            div()
                .flex()
                .gap(px(12.))
                .px(px(6.))
                .rounded(px(4.))
                .when_some(row_bg, |el, bg| el.bg(bg))
                .child(
                    div()
                        .w(px(32.))
                        .flex_none()
                        .text_color(rgb(t.ink_2))
                        .child(format!("{:>3}", idx + 1)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(text_color)
                        .child(line.to_owned()),
                ),
        );
    }

    rows.when(truncated, |view| {
        view.child(div().pt(px(8.)).child(ui::label("TRUNCATED · 预览已截断")))
    })
}
