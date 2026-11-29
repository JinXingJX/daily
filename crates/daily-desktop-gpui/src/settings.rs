use crate::composer::Composer;
use crate::sidecar::Sidecar;
pub use crate::workspace::Scope;
use crate::{theme, ui};
use gpui::{div, prelude::*, px, rgb, Context, Entity, SharedString, Window};
use serde_json::{json, Value};
use tokio::runtime::Handle;

pub struct SettingsEditor {
    client: Sidecar,
    background: Handle,
    text: Entity<Composer>,
    scopes: Vec<Scope>,
    selected: usize,
    refresh_seq: u64,
    loading: bool,
    saving: bool,
    status: Option<Result<(), String>>,
}

impl SettingsEditor {
    pub fn new(client: Sidecar, background: Handle, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| Composer::field(14, "JSON 设置", cx));
        let mut settings = Self {
            client,
            background,
            text,
            scopes: Vec::new(),
            selected: 0,
            refresh_seq: 0,
            loading: true,
            saving: false,
            status: None,
        };
        settings.refresh_from_host(cx);
        settings
    }

    pub fn refresh_from_host(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.refresh_seq = self.refresh_seq.wrapping_add(1);
        let seq = self.refresh_seq;
        let client = self.client.clone();
        self.loading = true;
        let request = self.background.spawn(async move {
            client
                .call::<Vec<Scope>>("get_settings_scopes", json!({}))
                .await
        });
        cx.spawn(async move |view, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |settings, cx| {
                if settings.refresh_seq != seq || settings.saving {
                    return;
                }
                settings.loading = false;
                match result {
                    Ok(scopes) => settings.sync_scopes(scopes, cx),
                    Err(error) => {
                        settings.status = Some(Err(error));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn has_unsaved_changes(&self, cx: &gpui::App) -> bool {
        self.saving
            || self
                .scopes
                .get(self.selected)
                .is_some_and(|scope| scope.editable && scope.content != self.text.read(cx).text())
    }

    pub fn sync_scopes(&mut self, scopes: Vec<Scope>, cx: &mut Context<Self>) {
        if scopes.is_empty() {
            return;
        }
        let dirty = self.has_unsaved_changes(cx);
        let selected_name = self
            .scopes
            .get(self.selected)
            .map(|scope| scope.scope.clone());
        self.scopes = scopes;
        let next_index = selected_name
            .as_deref()
            .and_then(|name| self.scopes.iter().position(|scope| scope.scope == name))
            .unwrap_or(0);
        self.selected = next_index;
        if !dirty {
            if let Some(scope) = self.scopes.get(next_index) {
                let content = scope.content.clone();
                if self.text.read(cx).text() != content {
                    self.text.update(cx, |text, cx| text.set_text(content, cx));
                }
            }
        }
        cx.notify();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(scope) = self.scopes.get(index) else {
            return;
        };
        self.selected = index;
        self.status = None;
        self.text
            .update(cx, |text, cx| text.set_text(scope.content.clone(), cx));
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.scopes.get(self.selected) else {
            return;
        };
        if !scope.editable || self.saving {
            return;
        }
        let client = self.client.clone();
        let scope = scope.scope.clone();
        let content = self.text.read(cx).text().to_owned();
        if !matches!(
            serde_json::from_str::<Value>(&content),
            Ok(Value::Object(_))
        ) {
            self.status = Some(Err("请输入一个有效的 JSON 对象。".into()));
            cx.notify();
            return;
        }
        self.saving = true;
        self.refresh_seq = self.refresh_seq.wrapping_add(1);
        self.status = None;
        let saved_scope = scope.clone();
        let sent = content.clone();
        let request = self.background.spawn(async move {
            client
                .call::<Value>(
                    "save_settings_file_content",
                    json!({ "input": { "scope": scope, "content": content } }),
                )
                .await
        });
        cx.spawn(async move |view, cx| {
            let result = request
                .await
                .map_err(|e| e.to_string())
                .and_then(|result| result)
                .map(|_| ());
            let _ = view.update(cx, |settings, cx| {
                settings.saving = false;
                let saved = result.is_ok();
                if saved {
                    if let Some(target) = settings
                        .scopes
                        .iter_mut()
                        .find(|entry| entry.scope == saved_scope)
                    {
                        target.content = sent;
                    }
                }
                settings.status = Some(result);
                if saved {
                    settings.refresh_from_host(cx);
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for SettingsEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let scope = self.scopes.get(self.selected);
        let selected = self.selected;
        let header = ui::view_header()
            .child(div().flex_1().child(ui::heading("设置")))
            .child(
                ui::track().children(self.scopes.iter().enumerate().map(|(index, scope)| {
                    let label = match scope.scope.as_str() {
                        "user" => "用户",
                        "project" => "项目",
                        "local" => "本地",
                        _ => "配置",
                    };
                    ui::segment(
                        SharedString::from(format!("scope-{}", scope.scope)),
                        label,
                        index == selected,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.has_unsaved_changes(cx) {
                            this.status = Some(Err("请先保存或放弃当前修改。".into()));
                            cx.notify();
                        } else {
                            this.select(index, cx);
                        }
                    }))
                })),
            );
        let mut body = div()
            .id("settings-editor")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(16.))
            .px(px(24.))
            .py(px(20.))
            .overflow_y_scroll();
        if let Some(scope) = scope {
            body = body.child(ui::mono(scope.path.clone()));
            if scope.editable {
                let save = if self.saving {
                    ui::key_off("save-config", "保存中…")
                } else {
                    ui::dyed("save-config", "保存")
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                };
                body = body
                    .child(
                        div()
                            .font_family(theme::MONO)
                            .text_size(px(13.))
                            .child(self.text.clone()),
                    )
                    .child(div().flex().gap(px(8.)).child(save).child(
                        ui::key("reset-config", "放弃修改").on_click(cx.listener(
                            |this, _, _, cx| {
                                if !this.saving {
                                    this.select(this.selected, cx);
                                }
                            },
                        )),
                    ));
            } else {
                body = body.child(
                    div()
                        .p(px(12.))
                        .rounded(px(5.))
                        .bg(rgb(t.well))
                        .border_1()
                        .border_color(rgb(t.line_shell))
                        .font_family(theme::MONO)
                        .text_size(px(12.))
                        .line_height(px(19.))
                        .child(scope.content.clone()),
                );
            }
        } else if self.loading {
            body = body.child(ui::muted("正在加载设置…"));
        } else {
            body = body.child(
                div().flex().gap(px(8.)).child(
                    ui::key("reload-scopes", "重新加载")
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_from_host(cx))),
                ),
            );
        }
        let body = body.when_some(self.status.clone(), |body, status| match status {
            Ok(()) => body.child(ui::notice("✓", false, "设置已保存")),
            Err(error) => body.child(ui::error(error)),
        });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .child(body)
    }
}
