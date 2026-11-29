use crate::composer::Composer;
use crate::plugin_host::PluginHost;
use crate::theme::{self, Cat};
use crate::ui;
use chrono::{Datelike, Days, NaiveDate};
use gpui::{div, prelude::*, px, rgb, Context, Entity, SharedString, Window};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::{io::Write, path::PathBuf};
use tokio::runtime::Handle;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    version: u32,
    id: String,
    date: String,
    title: String,
    body: String,
    created_at: i64,
    updated_at: i64,
    revision: u32,
    #[serde(flatten)]
    additional: BTreeMap<String, Value>,
}

impl Entry {
    fn new() -> Self {
        let now = chrono::Local::now();
        Self {
            version: 1,
            id: uuid::Uuid::new_v4().to_string(),
            date: now.format("%Y-%m-%d").to_string(),
            title: String::new(),
            body: String::new(),
            created_at: now.timestamp_millis(),
            updated_at: now.timestamp_millis(),
            revision: 0,
            additional: BTreeMap::from([
                ("sources".into(), json!([])),
                ("todos".into(), json!([])),
                ("insights".into(), json!({})),
            ]),
        }
    }

    fn label(&self) -> &str {
        if self.title.is_empty() {
            &self.date
        } else {
            &self.title
        }
    }
}

pub struct Journal {
    host: PluginHost,
    workspace: PathBuf,
    background: Handle,
    title: Entity<Composer>,
    body: Entity<Composer>,
    entries: Vec<Entry>,
    activity: BTreeMap<NaiveDate, usize>,
    day: Option<NaiveDate>,
    editing: Option<Entry>,
    loading: bool,
    saving: bool,
    ai_busy: Option<&'static str>,
    error: Option<String>,
    exported: Option<String>,
    invalid_files: usize,
}

impl Journal {
    pub fn new(
        host: PluginHost,
        workspace: PathBuf,
        background: Handle,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = cx.new(|cx| Composer::field(1, "日记标题", cx).on_paper());
        let body = cx.new(|cx| Composer::field(9, "写下今天发生的事…", cx).on_paper());
        let mut view = Self {
            host,
            workspace,
            background,
            title,
            body,
            entries: Vec::new(),
            activity: BTreeMap::new(),
            day: None,
            editing: None,
            loading: true,
            saving: false,
            ai_busy: None,
            error: None,
            exported: None,
            invalid_files: 0,
        };
        view.load(cx);
        view
    }

    pub fn is_busy(&self) -> bool {
        self.loading || self.saving || self.ai_busy.is_some()
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        let host = self.host.clone();
        let load = self.background.spawn(async move {
            let listing = host.directory("entries").await?;
            let mut entries = Vec::new();
            let mut skipped = 0;
            let mut files = listing.entries.iter().filter_map(|entry| {
                let name = &entry.name;
                let id = name.strip_suffix(".json")?;
                (!id.is_empty()
                    && id.len() <= 120
                    && id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    && !entry.is_directory)
                    .then_some((id.to_owned(), name.clone()))
            });
            loop {
                let mut pending = tokio::task::JoinSet::new();
                for (id, name) in files.by_ref().take(12) {
                    let host = host.clone();
                    pending.spawn(async move {
                        let entry: Entry = host.read_json(&format!("entries/{name}")).await.ok()?;
                        (entry.id == id && entry.version == 1).then_some(entry)
                    });
                }
                if pending.is_empty() {
                    break;
                }
                while let Some(entry) = pending.join_next().await {
                    match entry {
                        Ok(Some(entry)) => entries.push(entry),
                        _ => skipped += 1,
                    }
                }
            }
            entries.sort_by_key(|entry| std::cmp::Reverse(entry.created_at));
            let totals = activity(&entries);
            Ok::<_, String>((entries, totals, skipped))
        });
        cx.spawn(async move |view, cx| {
            let result = load
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |journal, cx| {
                journal.loading = false;
                match result {
                    Ok((entries, totals, invalid)) => {
                        journal.activity = totals;
                        journal.entries = entries;
                        journal.invalid_files = invalid;
                    }
                    Err(error) => journal.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn has_unsaved_changes(&self, cx: &gpui::App) -> bool {
        self.saving
            || self.editing.as_ref().is_some_and(|editing| {
                editing.title != self.title.read(cx).text()
                    || editing.body != self.body.read(cx).text()
            })
    }

    fn edit(&mut self, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_unsaved_changes(cx) {
            self.error = Some("先保存或放弃当前编辑。".into());
            cx.notify();
            return;
        }
        self.error = None;
        self.exported = None;
        self.title
            .update(cx, |title, cx| title.set_text(entry.title.clone(), cx));
        self.body
            .update(cx, |body, cx| body.set_text(entry.body.clone(), cx));
        self.editing = Some(entry);
        window.refresh();
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(base) = self.editing.clone() else {
            return;
        };
        let title = self.title.read(cx).text().to_owned();
        let body = self.body.read(cx).text().to_owned();
        let new = !self.entries.iter().any(|entry| entry.id == base.id);
        self.saving = true;
        self.error = None;
        let host = self.host.clone();
        let save = self.background.spawn(async move {
            let path = format!("entries/{}.json", base.id);
            let mut entry: Entry = match host.read_optional_text(&path).await? {
                Some(raw) => serde_json::from_str(&raw).map_err(|error| error.to_string())?,
                None if new => base.clone(),
                None => return Err("这篇日记已被移除。当前草稿仍保留。".to_owned()),
            };
            if entry.version != 1 || entry.id != base.id {
                return Err("日记格式已变化。当前草稿仍保留。".into());
            }
            if (entry.title != base.title && entry.title != title)
                || (entry.body != base.body && entry.body != body)
            {
                return Err("这篇日记已在别处修改。当前草稿仍保留。".into());
            }
            entry.title = title;
            entry.body = body;
            entry.updated_at = chrono::Utc::now().timestamp_millis();
            entry.revision = entry.revision.saturating_add(1);
            let content = serde_json::to_string(&entry).map_err(|error| error.to_string())?;
            host.write_text(&path, &content).await?;
            Ok::<_, String>(entry)
        });
        cx.spawn(async move |view, cx| {
            let result = save
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |journal, cx| {
                journal.saving = false;
                match result {
                    Ok(entry) => {
                        journal.entries.retain(|old| old.id != entry.id);
                        journal.entries.push(entry.clone());
                        journal
                            .entries
                            .sort_by_key(|entry| std::cmp::Reverse(entry.created_at));
                        if let Ok(day) = entry.date.parse() {
                            let daily_total = journal
                                .entries
                                .iter()
                                .filter(|item| item.date == entry.date)
                                .map(|item| crate::text::count_words(&item.body, false))
                                .sum();
                            journal.activity.insert(day, daily_total);
                        }
                        journal.editing = Some(entry);
                    }
                    Err(error) => journal.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        let Some(mut entry) = self.editing.clone() else {
            return;
        };
        entry.title = self.title.read(cx).text().to_owned();
        entry.body = self.body.read(cx).text().to_owned();
        let filename = entry.date.parse::<NaiveDate>().map_or_else(
            |_| "journal.md".to_owned(),
            |date| format!("journal-{date}.md"),
        );
        let target = cx.prompt_for_new_path(&self.workspace, Some(&filename));
        let content = markdown(&entry);
        let write = self.background.spawn(async move {
            let Some(path) = target
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?
            else {
                return Ok(None);
            };
            let parent = path
                .parent()
                .ok_or_else(|| "无法确定导出目录。".to_owned())?;
            let mut file =
                tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
            file.write_all(content.as_bytes())
                .map_err(|error| error.to_string())?;
            file.persist(&path).map_err(|error| error.to_string())?;
            Ok::<_, String>(Some(path.display().to_string()))
        });
        cx.spawn(async move |view, cx| {
            let result = write
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |journal, cx| {
                match result {
                    Ok(Some(path)) => journal.exported = Some(path),
                    Err(error) => journal.error = Some(error),
                    Ok(None) => return,
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_ai(&mut self, kind: &'static str, label: &'static str, cx: &mut Context<Self>) {
        if self.saving || self.ai_busy.is_some() {
            return;
        }
        if self.has_unsaved_changes(cx) {
            self.error = Some("请先保存当前日记修改，再运行 AI 分析。".into());
            cx.notify();
            return;
        }
        let Some(entry) = self.editing.clone() else {
            return;
        };
        if !self.entries.iter().any(|item| item.id == entry.id) {
            self.error = Some("请先保存这篇新日记，再运行 AI 分析。".into());
            cx.notify();
            return;
        }
        self.ai_busy = Some(label);
        self.error = None;
        let host = self.host.clone();
        let entry_id = entry.id.clone();
        let task = self.background.spawn(async move {
            host.run_task(
                kind,
                label,
                &entry_id,
                Some(&format!("{entry_id}:{kind}")),
                json!({
                    "entryId": entry_id,
                    "language": "zh-CN",
                }),
            )
            .await?;
            let updated: Entry = host.read_json(&format!("entries/{entry_id}.json")).await?;
            Ok::<_, String>(updated)
        });
        cx.spawn(async move |view, cx| {
            let result = task
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = view.update(cx, |journal, cx| {
                journal.ai_busy = None;
                match result {
                    Ok(updated) => {
                        journal.entries.retain(|old| old.id != updated.id);
                        journal.entries.push(updated.clone());
                        journal
                            .entries
                            .sort_by_key(|item| std::cmp::Reverse(item.created_at));
                        if journal
                            .editing
                            .as_ref()
                            .is_some_and(|current| current.id == updated.id)
                        {
                            journal.editing = Some(updated);
                        }
                    }
                    Err(error) => journal.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn insights_panel(&self, entry: &Entry) -> Option<gpui::Div> {
        let insights = entry.additional.get("insights")?.as_object()?;
        let t = ui::t();
        let mut cards = Vec::new();
        if let Some(summary) = insights
            .get("summary")
            .and_then(|v| v["summary"].as_str())
            .filter(|s| !s.trim().is_empty())
        {
            let points: Vec<String> = insights["summary"]["points"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|s| format!("· {s}"))
                .collect();
            cards.push(
                ui::paper()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(24.))
                    .py(px(18.))
                    .child(ui::label("AI 摘要 SUMMARY"))
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(22.))
                            .child(summary.to_owned()),
                    )
                    .children(points.into_iter().map(|p| {
                        div()
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .text_color(rgb(t.ink_2))
                            .child(p)
                    })),
            );
        }
        if let Some(body) = insights
            .get("social")
            .and_then(|v| v["body"].as_str())
            .filter(|s| !s.trim().is_empty())
        {
            let title = insights["social"]["title"].as_str().unwrap_or("");
            cards.push(
                ui::paper()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(24.))
                    .py(px(18.))
                    .child(ui::label("社交草稿 SOCIAL DRAFT"))
                    .when(!title.is_empty(), |card| {
                        card.child(
                            div()
                                .text_size(px(15.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(title.to_owned()),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(22.))
                            .child(body.to_owned()),
                    ),
            );
        }
        if let Some(todos) = insights
            .get("todos")
            .and_then(|v| v["todos"].as_array())
            .filter(|arr| !arr.is_empty())
        {
            cards.push(
                ui::paper()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(24.))
                    .py(px(18.))
                    .child(ui::label("待办与复查 TODOS"))
                    .children(todos.iter().filter_map(|item| {
                        let title = item["title"].as_str()?;
                        let kind = item["kind"].as_str().unwrap_or("plan");
                        let due = item["due"].as_str().unwrap_or("");
                        let evidence = item["evidence"].as_str().unwrap_or("");
                        let heading = if due.is_empty() {
                            format!("[{kind}] {title}")
                        } else {
                            format!("[{kind}] {title} · {due}")
                        };
                        Some(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(div().text_size(px(13.)).child(heading))
                                .when(!evidence.is_empty(), |row| {
                                    row.child(ui::muted(format!("依据：{evidence}")))
                                }),
                        )
                    })),
            );
        }
        if cards.is_empty() {
            return None;
        }
        Some(div().flex().flex_col().gap(px(12.)).children(cards))
    }

    fn heatmap(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let olive = Cat::Olive.main();
        let today = chrono::Local::now().date_naive();
        let days = calendar(today, 13);
        let active = if self.activity.get(&today).copied().unwrap_or_default() > 0 {
            today
        } else {
            today.pred_opt().unwrap_or(today)
        };
        let streak = std::iter::successors(Some(active), |day| day.pred_opt())
            .take_while(|day| self.activity.get(day).copied().unwrap_or_default() > 0)
            .count();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(ui::label("足迹 · 13 周"))
                    .child(ui::screen().child(format!("{streak} DAYS"))),
            )
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .children(days.chunks(7).map(|week| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .children(week.iter().copied().map(|date| {
                                let count = self.activity.get(&date).copied().unwrap_or_default();
                                let fill = match count {
                                    0 => theme::color(t.line_shell),
                                    1..=99 => theme::alpha(olive, 0.35),
                                    100..=299 => theme::alpha(olive, 0.6),
                                    300..=799 => theme::alpha(olive, 0.8),
                                    _ => theme::color(olive),
                                };
                                div()
                                    .id(SharedString::from(date.to_string()))
                                    .size(px(12.))
                                    .rounded(px(2.))
                                    .bg(fill)
                                    .cursor_pointer()
                                    .when(self.day == Some(date), |cell| {
                                        cell.border_1().border_color(rgb(t.ink))
                                    })
                                    .on_click(cx.listener(move |journal, _, _, cx| {
                                        journal.day = (journal.day != Some(date)).then_some(date);
                                        cx.notify();
                                    }))
                            }))
                    })),
            )
            .when_some(self.day, |view, day| {
                let count = self.activity.get(&day).copied().unwrap_or_default();
                view.child(
                    ui::key("journal-clear-day", format!("{day} · {count} 字  ×"))
                        .px(px(12.))
                        .on_click(cx.listener(|journal, _, _, cx| {
                            journal.day = None;
                            cx.notify();
                        })),
                )
            })
    }
}

fn calendar(end: NaiveDate, weeks: u64) -> Vec<NaiveDate> {
    let saturday = end + Days::new(u64::from(6 - end.weekday().num_days_from_sunday()));
    (0..weeks * 7)
        .rev()
        .map(|days| saturday - Days::new(days))
        .collect()
}

fn activity(entries: &[Entry]) -> BTreeMap<NaiveDate, usize> {
    let mut totals = BTreeMap::new();
    for entry in entries {
        if let Ok(day) = entry.date.parse() {
            *totals.entry(day).or_default() += crate::text::count_words(&entry.body, false);
        }
    }
    totals
}

fn markdown(entry: &Entry) -> String {
    let mut content = format!(
        "# {}\n\n{}\n\n{}\n\n",
        entry.label(),
        entry.date,
        entry.body
    );
    if let Some(sources) = entry
        .additional
        .get("sources")
        .and_then(Value::as_array)
        .filter(|list| !list.is_empty())
    {
        content.push_str("## Sources\n\n");
        for source in sources {
            content.push_str(&format!(
                "{}\n\n{}\n\n",
                source["url"].as_str().unwrap_or_default(),
                source["text"].as_str().unwrap_or_default()
            ));
        }
    }
    if let Some(summary) = entry
        .additional
        .get("insights")
        .and_then(|insights| insights["summary"]["summary"].as_str())
    {
        content.push_str(&format!("## Summary\n\n{summary}\n\n"));
    }
    if let Some(todos) = entry
        .additional
        .get("todos")
        .and_then(Value::as_array)
        .filter(|list| !list.is_empty())
    {
        content.push_str("## Follow-ups\n\n");
        for todo in todos {
            let mark = if todo["done"] == true { 'x' } else { ' ' };
            let kind = todo["kind"].as_str().unwrap_or_default();
            let title = todo["title"].as_str().unwrap_or_default();
            content.push_str(&format!("- [{mark}] [{kind}] {title}"));
            if let Some(due) = todo["due"].as_str().filter(|date| !date.is_empty()) {
                content.push_str(&format!(" ({due})"));
            }
            content.push('\n');
        }
        content.push('\n');
    }
    content
}

impl Render for Journal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let editing = self.editing.as_ref().map(|entry| entry.id.clone());
        let new_entry = if self.editing.is_some() {
            ui::key("new-entry", "写一篇")
        } else {
            ui::dyed("new-entry", "写一篇")
        };
        let header =
            ui::workbench_header(Cat::Olive, "日记")
                .when(self.editing.is_some(), |header| {
                    header.child(
                        ui::key("export-journal", "导出 Markdown")
                            .on_click(cx.listener(|this, _, _, cx| this.export(cx))),
                    )
                })
                .child(new_entry.on_click(
                    cx.listener(|this, _, window, cx| this.edit(Entry::new(), window, cx)),
                ));
        let list = div()
            .id("journal-list")
            .w(px(256.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(16.))
            .px(px(20.))
            .py(px(20.))
            .overflow_y_scroll()
            .child(self.heatmap(cx))
            .child(
                div().flex().flex_col().flex_none().gap(px(8.)).children(
                    self.entries
                        .iter()
                        .filter(|entry| self.day.is_none_or(|day| entry.date.parse() == Ok(day)))
                        .map(|entry| {
                            let selected = entry.clone();
                            let id = SharedString::from(entry.id.clone());
                            let item = if editing.as_deref() == Some(entry.id.as_str()) {
                                ui::ticket_current(
                                    id,
                                    Cat::Olive,
                                    entry.date.clone(),
                                    format!("{} 字", crate::text::count_words(&entry.body, false)),
                                    entry.label().to_owned(),
                                )
                            } else {
                                ui::ticket_row(
                                    id,
                                    entry.label().to_owned(),
                                    ui::short_date(&entry.date),
                                )
                            };
                            item.on_click(cx.listener(move |this, _, window, cx| {
                                this.edit(selected.clone(), window, cx)
                            }))
                        }),
                ),
            )
            .when(self.invalid_files > 0, |list| {
                list.child(ui::error(format!("{} 篇日记读取失败", self.invalid_files)))
            });
        let mut editor = div()
            .id("journal-editor")
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(16.))
            .px(px(24.))
            .py(px(20.))
            .border_l_1()
            .border_color(rgb(t.plate_line))
            .overflow_y_scroll();
        if let Some(error) = &self.error {
            editor = editor.child(ui::error(error.clone()));
        }
        if let Some(path) = &self.exported {
            editor = editor.child(ui::notice("✓", false, format!("已导出到 {path}")));
        }
        if let Some(entry) = &self.editing {
            let save = if self.saving {
                ui::key_off("save-journal", "保存中…")
            } else {
                ui::dyed("save-journal", "保存")
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
            };
            let ai_running = self.ai_busy.is_some();
            let ai_bar = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(save)
                .child(ui::key("reset-journal", "放弃编辑").on_click(cx.listener(
                    |this, _, _, cx| {
                        if this.saving {
                            return;
                        }
                        if let Some(entry) = &this.editing {
                            this.title
                                .update(cx, |title, cx| title.set_text(entry.title.clone(), cx));
                            this.body
                                .update(cx, |body, cx| body.set_text(entry.body.clone(), cx));
                            this.error = None;
                            cx.notify();
                        }
                    },
                )))
                .child(if ai_running {
                    ui::key_off("journal-ai-summary", "AI 摘要")
                } else {
                    ui::key("journal-ai-summary", "AI 摘要").on_click(cx.listener(
                        |this, _, _, cx| this.run_ai("journal.summary", "生成日记摘要", cx),
                    ))
                })
                .child(if ai_running {
                    ui::key_off("journal-ai-social", "社交草稿")
                } else {
                    ui::key("journal-ai-social", "社交草稿").on_click(cx.listener(
                        |this, _, _, cx| this.run_ai("journal.social", "生成社交草稿", cx),
                    ))
                })
                .child(if ai_running {
                    ui::key_off("journal-ai-todos", "提取待办")
                } else {
                    ui::key("journal-ai-todos", "提取待办").on_click(cx.listener(
                        |this, _, _, cx| this.run_ai("journal.todos", "提取待办事项", cx),
                    ))
                });
            let insights = self.insights_panel(entry);
            editor = editor
                .when_some(self.ai_busy, |view, label| {
                    view.child(ui::working("journal-ai-working", label))
                })
                .child(
                    ui::paper()
                        .flex()
                        .flex_col()
                        .gap(px(16.))
                        .px(px(48.))
                        .py(px(40.))
                        .child(
                            div()
                                .font_family(theme::MONO)
                                .text_size(px(11.))
                                .line_height(px(16.))
                                .text_color(rgb(ui::t().ink_3))
                                .child(entry.date.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(20.))
                                .font_weight(gpui::FontWeight::BOLD)
                                .child(self.title.clone()),
                        )
                        .child(div().text_size(px(16.)).child(self.body.clone())),
                )
                .child(ai_bar)
                .when_some(insights, |view, panel| view.child(panel));
        } else if self.loading {
            editor = editor.child(ui::working("journal-loading", "LOADING"));
        } else {
            editor = editor.child(ui::empty("选择一篇日记，或写一篇新的"));
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().flex().child(list).child(editor))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_entry_round_trip_preserves_existing_extra_fields() {
        let mut entry = Entry::new();
        entry
            .additional
            .insert("image".into(), json!({"path":"images/example.png"}));
        let data = serde_json::to_value(entry).unwrap();
        let mut decoded = serde_json::from_value::<Entry>(data.clone()).unwrap();
        decoded.body = "第二段".into();
        let encoded = serde_json::to_value(decoded).unwrap();
        assert_eq!(encoded["body"], "第二段");
        assert_eq!(encoded["image"], data["image"]);
        assert_eq!(encoded["insights"], data["insights"]);
    }

    #[test]
    fn calendar_aggregates_words_across_entries_and_keeps_week_alignment() {
        let today: NaiveDate = "2026-01-01".parse().unwrap();
        let days = calendar(today, 13);
        assert_eq!(days.len(), 91);
        assert_eq!(days[0].weekday(), chrono::Weekday::Sun);
        assert_eq!(days[90].to_string(), "2026-01-03");
        let mut entry = Entry::new();
        entry.date = today.to_string();
        entry.body = "你好 world 🙂".into();
        assert_eq!(activity(&[entry.clone(), entry])[&today], 6);
    }

    #[test]
    fn markdown_export_includes_existing_insights_sources_and_todos() {
        let mut entry = Entry::new();
        entry.title = "标题".into();
        entry.body = "正文".into();
        entry.additional.insert(
            "sources".into(),
            json!([{"url": "https://example.org", "text": "证据"}]),
        );
        entry
            .additional
            .insert("insights".into(), json!({"summary": {"summary": "分析"}}));
        entry.additional.insert(
            "todos".into(),
            json!([{"title": "核对", "kind": "verify", "due": "2026-12-01", "done": true}]),
        );
        let text = markdown(&entry);
        assert!(text.starts_with("# 标题\n\n"));
        assert!(text.contains("## Sources\n\nhttps://example.org\n\n证据"));
        assert!(text.contains("## Summary\n\n分析"));
        assert!(text.contains("- [x] [verify] 核对 (2026-12-01)"));
    }
}
