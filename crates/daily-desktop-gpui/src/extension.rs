use crate::sidecar::Sidecar;
use crate::ui;
use gpui::{div, prelude::*, px, Context, SharedString, Window};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::runtime::Handle;

#[derive(Deserialize)]
struct Screen {
    title: Option<String>,
    #[serde(default)]
    elements: Vec<Element>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Element {
    Text { text: String },
    Button { id: String, label: String },
}

pub struct Extension {
    client: Sidecar,
    background: Handle,
    plugin_id: String,
    view_id: String,
    name: String,
    screen: Option<Screen>,
    pending: bool,
    error: Option<String>,
}

impl Extension {
    pub fn new(
        client: Sidecar,
        background: Handle,
        plugin_id: String,
        view_id: String,
        name: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            client,
            background,
            plugin_id,
            view_id,
            name,
            screen: None,
            pending: false,
            error: None,
        };
        view.request(None, cx);
        view
    }

    fn request(&mut self, action: Option<String>, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        self.pending = true;
        self.error = None;
        let client = self.client.clone();
        let plugin_id = self.plugin_id.clone();
        let view_id = self.view_id.clone();
        let open = self.screen.is_none() && action.is_none();
        let query = self.background.spawn(async move {
            if open {
                client
                    .call::<Value>(
                        "native_plugin_dispatch",
                        json!({
                            "input": { "pluginId": plugin_id, "event": { "kind": "activate" } },
                        }),
                    )
                    .await?;
            }
            let event = match action {
                Some(id) => json!({ "kind": "action", "id": id, "viewId": view_id }),
                None => json!({ "kind": "open_view", "viewId": view_id }),
            };
            client
                .call::<Screen>(
                    "native_plugin_dispatch",
                    json!({ "input": { "pluginId": plugin_id, "event": event } }),
                )
                .await
        });
        cx.spawn(async move |entity, cx| {
            let result = query
                .await
                .map_err(|e| e.to_string())
                .and_then(|result| result);
            let _ = entity.update(cx, |extension, cx| {
                extension.pending = false;
                match result {
                    Ok(screen) if screen.elements.len() <= 256 => extension.screen = Some(screen),
                    Ok(_) => extension.error = Some("扩展视图元素过多。".into()),
                    Err(error) => extension.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for Extension {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .screen
            .as_ref()
            .and_then(|screen| screen.title.clone())
            .unwrap_or_else(|| self.name.clone());
        let mut stack = div()
            .id("extension-screen")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(16.))
            .px(px(24.))
            .py(px(20.))
            .overflow_y_scroll();
        if let Some(screen) = &self.screen {
            for element in &screen.elements {
                match element {
                    Element::Text { text } => {
                        stack = stack.child(
                            div()
                                .text_size(px(14.))
                                .line_height(px(24.))
                                .child(text.clone()),
                        )
                    }
                    Element::Button { id, label } => {
                        let action = id.clone();
                        stack = stack.child(
                            div().flex().child(
                                ui::key(
                                    SharedString::from(format!("extension-action:{id}")),
                                    label.clone(),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| this.request(Some(action.clone()), cx),
                                )),
                            ),
                        );
                    }
                }
            }
        }
        let stack = stack
            .when(self.pending, |stack| {
                stack.child(ui::working("extension-pending", "WORKING"))
            })
            .when_some(self.error.clone(), |stack, error| {
                stack.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(ui::error(error).flex_1())
                        .child(
                            ui::key("retry-extension", "重试")
                                .on_click(cx.listener(|this, _, _, cx| this.request(None, cx))),
                        ),
                )
            });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                ui::view_header()
                    .child(ui::cat_square(crate::theme::Cat::Charcoal, 24.))
                    .child(div().flex_1().min_w_0().child(ui::heading(title))),
            )
            .child(stack)
    }
}
