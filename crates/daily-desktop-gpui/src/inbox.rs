use crate::sidecar::Sidecar;
use crate::ui;
use gpui::{div, prelude::*, px, rgb, Context, SharedString, Task, Window};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::runtime::Handle;

#[derive(Deserialize)]
struct Listing {
    tasks: Vec<WorkspaceTask>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceTask {
    id: String,
    title: String,
    plugin_id: String,
    status: String,
    error: Option<String>,
}

pub struct Inbox {
    client: Sidecar,
    background: Handle,
    tasks: Vec<WorkspaceTask>,
    polling: Option<Task<()>>,
    error: Option<String>,
    working: bool,
}

impl Inbox {
    pub fn new(client: Sidecar, background: Handle, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            client,
            background,
            tasks: Vec::new(),
            polling: None,
            error: None,
            working: false,
        };
        view.poll(cx);
        view
    }

    pub fn has_active(&self) -> bool {
        self.tasks.iter().any(|task| {
            matches!(
                task.status.as_str(),
                "queued" | "running" | "waiting_input" | "cancelling"
            )
        })
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let (sender, mut results) = tokio::sync::mpsc::channel(1);
        self.background.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(2));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = sender.closed() => return,
                    _ = tick.tick() => {
                        let result = client.call::<Listing>("list_workspace_tasks", json!({})).await;
                        if sender.send(result).await.is_err() { return; }
                    }
                }
            }
        });
        self.polling = Some(cx.spawn(async move |view, cx| {
            while let Some(result) = results.recv().await {
                if view
                    .update(cx, |inbox, cx| {
                        match result {
                            Ok(list) => {
                                inbox.tasks = list.tasks;
                                inbox.error = None;
                            }
                            Err(error) => {
                                crate::log::warn("inbox", "list_workspace_tasks failed", &error);
                                inbox.error = Some(error);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn action(&mut self, id: String, action: &'static str, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        self.working = true;
        self.error = None;
        let client = self.client.clone();
        let request = self.background.spawn(async move {
            client
                .call::<Value>(
                    "workspace_task",
                    json!({"input": {"taskId": id, "action": action}}),
                )
                .await
        });
        cx.spawn(async move |view, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |inbox, cx| {
                inbox.working = false;
                inbox.error = result.err();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn plugin_name(id: &str) -> &str {
    match id {
        crate::journal::PLUGIN_ID => "日记",
        crate::writer::ID => "Writer",
        crate::short_drama::ID => "短剧工坊",
        crate::timeline::ID => "交易 Timeline",
        _ => id,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Group {
    Input,
    Running,
    Failed,
    Done,
}

impl Inbox {
    fn row(&self, task: &WorkspaceTask, cx: &Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let id = task.id.clone();
        let cat = crate::theme::plugin_cat(&task.plugin_id);
        // The group header already names the usual state; a row only says its state when it
        // differs from the group's.
        let (word, action, reveal) = match task.status.as_str() {
            "queued" => (
                Some(("QUEUED", t.status_idle)),
                Some(("取消", "cancel")),
                true,
            ),
            "running" | "waiting_input" => (None, Some(("取消", "cancel")), true),
            "cancelling" => (Some(("STOPPING", t.status_idle)), None, false),
            "completed" => (None, None, false),
            "cancelled" => (Some(("CANCELLED", t.status_idle)), None, false),
            "interrupted" => (
                Some(("PAUSED", t.status_pending)),
                Some(("继续", "retry")),
                false,
            ),
            _ => (None, Some(("重试", "retry")), false),
        };
        let group = SharedString::from(format!("task-row-{id}"));
        div()
            .group(group.clone())
            .flex()
            .items_start()
            .gap(px(10.))
            .py(px(10.))
            .border_b(px(1.))
            .border_color(rgb(t.line_shell))
            .child(ui::cat_square(cat, 12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(20.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(task.title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(ui::muted(plugin_name(&task.plugin_id).to_owned()))
                            .when_some(word, |line, (word, color)| {
                                line.child(ui::status(word, color))
                            }),
                    )
                    .when_some(task.error.clone(), |row, error| row.child(ui::error(error))),
            )
            .when_some(action, |row, (label, action)| {
                row.child(
                    div()
                        .flex_none()
                        .when(reveal, |slot| {
                            slot.opacity(0.)
                                .group_hover(group, |style| style.opacity(1.))
                        })
                        .child(
                            ui::key(SharedString::from(format!("task-{id}")), label)
                                .px(px(12.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.action(id.clone(), action, cx)
                                })),
                        ),
                )
            })
    }
}

impl Render for Inbox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let group_of = |status: &str| match status {
            "waiting_input" => Group::Input,
            "queued" | "running" | "cancelling" => Group::Running,
            "completed" | "cancelled" => Group::Done,
            _ => Group::Failed,
        };
        let t = ui::t();
        let sections = [
            (Group::Input, "INPUT · 等待输入", t.status_pending),
            (Group::Running, "RUNNING · 运行中", t.status_online),
            (Group::Failed, "ERROR · 失败", t.status_error),
            (Group::Done, "DONE · 已结束", t.status_idle),
        ];
        let mut body = div()
            .id("background-tasks")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(24.))
            .px(px(20.))
            .py(px(16.))
            .overflow_y_scroll();
        if self.tasks.is_empty() {
            body = body.child(ui::muted("暂无任务"));
        }
        if let Some(error) = self.error.clone() {
            body = body.child(ui::error(error));
        }
        for (group, title, color) in sections {
            let tasks: Vec<_> = self
                .tasks
                .iter()
                .filter(|task| group_of(&task.status) == group)
                .collect();
            if tasks.is_empty() {
                continue;
            }
            body = body.child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .child(ui::status(format!("{title} {}", tasks.len()), color))
                    .children(tasks.into_iter().map(|task| self.row(task, cx))),
            );
        }
        ui::plate()
            .w(px(300.))
            .h_full()
            .flex_shrink_0()
            .border_l(px(1.))
            .border_color(rgb(t.line_shell))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                ui::view_header()
                    .px(px(20.))
                    .child(div().flex_1().child(ui::heading("待处理")))
                    .child(ui::mono(self.tasks.len().to_string())),
            )
            .child(body)
    }
}
