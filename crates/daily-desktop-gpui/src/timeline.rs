use crate::composer::Composer;
use crate::plugin_host::PluginHost;
use crate::theme::{self, Cat};
use crate::ui;
use chrono::{DateTime, SecondsFormat, Utc};
use gpui::{div, prelude::*, px, rgb, Context, Entity, SharedString, Window};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::runtime::Handle;

const STATE_KEY: &str = "timeline.state.v1";
const LEASE: &str = "timeline.automation.lock";
const MAX_EVENTS: usize = 300;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    id: String,
    title: String,
    scheduled_at: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    impact: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    symbols: Vec<String>,
    #[serde(default)]
    thesis: String,
    #[serde(default)]
    rationale: String,
    #[serde(default)]
    source_urls: Vec<String>,
    #[serde(default)]
    failure_reason: Option<String>,
    #[serde(default)]
    analysis: Option<Analysis>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Analysis {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    market_reaction: String,
    #[serde(default)]
    evidence: Vec<Evidence>,
}

#[derive(Deserialize)]
struct Evidence {
    title: String,
    url: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Impact {
    High,
    #[default]
    Medium,
    Low,
}

impl Impact {
    fn id(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::High => "高影响",
            Self::Medium => "中影响",
            Self::Low => "低影响",
        }
    }
}

enum Update {
    Add(Value),
    Dismiss(String),
}

impl Update {
    fn apply(self, state: &mut Value, now: i64) -> Result<Option<String>, String> {
        let events = state["events"].as_array_mut().ok_or("事件列表格式无效。")?;
        let selected = match self {
            Self::Add(event) => {
                if events.len() >= MAX_EVENTS {
                    return Err("事件数量已达到 Timeline 的上限。".into());
                }
                let id = event["id"].as_str().ok_or("缺少事件 ID。")?.to_owned();
                events.push(event);
                Some(id)
            }
            Self::Dismiss(id) => {
                let event = events
                    .iter_mut()
                    .find(|event| event["id"] == id)
                    .ok_or("该事件已被移除。")?;
                if event["status"] == "analyzing"
                    && event["lease"]["expiresAt"]
                        .as_i64()
                        .is_some_and(|expires| expires > now)
                {
                    return Err("此事件正在分析，请稍后移出。".into());
                }
                event["status"] = json!("dismissed");
                event["lease"] = Value::Null;
                event["updatedAt"] = json!(now);
                None
            }
        };
        state["updatedAt"] = json!(now);
        Ok(selected)
    }
}

pub struct Timeline {
    host: PluginHost,
    background: Handle,
    search: Entity<Composer>,
    search_query: String,
    title: Entity<Composer>,
    time: Entity<Composer>,
    symbols: Entity<Composer>,
    thesis: Entity<Composer>,
    events: Vec<Event>,
    selected: Option<String>,
    adding: bool,
    impact: Impact,
    show_dismissed: bool,
    busy: bool,
    error: Option<String>,
}

impl Timeline {
    pub fn new(host: PluginHost, background: Handle, cx: &mut Context<Self>) -> Self {
        Self {
            host,
            background,
            search: cx.new(|cx| Composer::field(1, "标题、分类或标的", cx)),
            search_query: String::new(),
            title: cx.new(|cx| Composer::field(1, "事件标题", cx)),
            time: cx.new(|cx| Composer::field(1, "如 2026-11-27T21:30:00+08:00", cx)),
            symbols: cx.new(|cx| Composer::field(1, "标的，用逗号分隔", cx)),
            thesis: cx.new(|cx| Composer::field(4, "关注点", cx)),
            events: Vec::new(),
            selected: None,
            adding: false,
            impact: Impact::default(),
            show_dismissed: false,
            busy: false,
            error: None,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.request(None, cx);
    }

    fn run_cycle(&mut self, analyze_event_id: Option<String>, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let host = self.host.clone();
        let title = if analyze_event_id.is_some() {
            "核查市场事件"
        } else {
            "扫描市场动态"
        };
        let scope = analyze_event_id.clone().unwrap_or_else(|| "market".into());
        let input = match &analyze_event_id {
            Some(id) => json!({ "options": { "analyzeEventId": id } }),
            None => json!({ "options": { "forceDiscovery": true } }),
        };
        let request = self.background.spawn(async move {
            host.run_task(
                "timeline.cycle",
                title,
                &scope,
                Some("timeline.cycle"),
                input,
            )
            .await?;
            let state = host.storage(STATE_KEY).await?;
            Ok::<_, String>(events(&state))
        });
        cx.spawn(async move |entity, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = entity.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(events) => view.events = events,
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let event = manual_event(
            self.title.read(cx).text(),
            self.time.read(cx).text(),
            self.symbols.read(cx).text(),
            self.thesis.read(cx).text(),
            self.impact,
            Utc::now().timestamp_millis(),
        );
        match event {
            Ok(event) => self.request(Some(Update::Add(event)), cx),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn request(&mut self, update: Option<Update>, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let host = self.host.clone();
        let request = self.background.spawn(async move {
            let Some(update) = update else {
                let state = host.storage(STATE_KEY).await?;
                return Ok((events(&state), None));
            };
            host.with_lease(
                LEASE,
                30_000,
                "Timeline 正忙，请稍后重试。",
                async || {
                    let mut state = host.storage(STATE_KEY).await?;
                    let now = Utc::now().timestamp_millis();
                    if state.is_null() {
                        state = default_state(now);
                    } else if !state.is_object()
                        || state["version"].as_u64().is_some_and(|version| version > 3)
                    {
                        return Err("此时间线使用了当前版本无法更新的数据格式。".into());
                    }
                    let selected = update.apply(&mut state, now)?;
                    host.set_storage(STATE_KEY, &state).await?;
                    Ok((events(&state), selected))
                },
            )
            .await
        });
        cx.spawn(async move |entity, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = entity.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok((events, new_event)) => {
                        view.events = events;
                        if let Some(id) = new_event {
                            view.selected = Some(id);
                            view.adding = false;
                            for editor in [&view.title, &view.time, &view.symbols, &view.thesis] {
                                editor.update(cx, |editor, cx| editor.clear(cx));
                            }
                        }
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn form(&self, cx: &Context<Self>) -> impl IntoElement {
        let labelled = |title: &'static str, field: Entity<Composer>| {
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(ui::label(title))
                .child(field)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .max_w(px(640.))
            .child(ui::heading("新建事件"))
            .child(labelled("标题 TITLE", self.title.clone()))
            .child(labelled("计划时间（含 UTC 偏移）", self.time.clone()))
            .child(labelled("标的 SYMBOLS", self.symbols.clone()))
            .child(labelled("关注点 THESIS", self.thesis.clone()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(ui::label("影响 IMPACT"))
                    .child(
                        ui::track().children([Impact::High, Impact::Medium, Impact::Low].map(
                            |impact| {
                                ui::segment(impact.id(), impact.label(), self.impact == impact)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.impact = impact;
                                        cx.notify();
                                    }))
                            },
                        )),
                    ),
            )
            .child(
                div().flex().gap(px(8.)).child(
                    ui::dyed("create-event", "保存事件")
                        .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                ),
            )
    }

    fn detail(&self, event: &Event, cx: &Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let id = event.id.clone();
        let (word, color) = event_state(&event.status);
        let section = |title: &'static str, text: String| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .font_family(theme::MONO)
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(t.ink_3))
                        .child(title),
                )
                .child(div().text_size(px(14.)).line_height(px(24.)).child(text))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .max_w(px(720.))
            .child(
                ui::paper()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .px(px(24.))
                    .py(px(20.))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(12.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(18.))
                                    .line_height(px(28.))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(event.title.clone()),
                            )
                            .when(event.impact == "high", |row| row.child(high_impact()))
                            .child(ui::status(word, color)),
                    )
                    .child(
                        div()
                            .font_family(theme::MONO)
                            .text_size(px(12.))
                            .line_height(px(20.))
                            .text_color(rgb(t.ink_3))
                            .child(format!(
                                "{} · {} · {}",
                                event_time(event),
                                event.category,
                                event_impact(&event.impact)
                            )),
                    )
                    .when(!event.symbols.is_empty(), |view| {
                        view.child(section("标的 SYMBOLS", event.symbols.join(" · ")))
                    })
                    .when(!event.thesis.is_empty(), |view| {
                        view.child(section("事前假设 THESIS", event.thesis.clone()))
                    })
                    .when(!event.rationale.is_empty(), |view| {
                        view.child(section("理由 RATIONALE", event.rationale.clone()))
                    })
                    .when_some(event.failure_reason.clone(), |view, reason| {
                        view.child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(t.status_error))
                                .child(reason),
                        )
                    })
                    .when(event.status == "analyzing", |view| {
                        view.child(ui::working("event-analyzing", "ANALYZING"))
                    })
                    .when_some(event.analysis.as_ref(), |view, analysis| {
                        view.child(
                            div()
                                .pt(px(16.))
                                .border_t(px(1.5))
                                .border_dashed()
                                .border_color(rgb(t.field_edge))
                                .flex()
                                .flex_col()
                                .gap(px(12.))
                                .child(section("结论 SUMMARY", analysis.summary.clone()))
                                .child(section(
                                    "市场反应 REACTION",
                                    analysis.market_reaction.clone(),
                                ))
                                .children(
                                    analysis.evidence.iter().map(|evidence| {
                                        evidence_row(&evidence.title, &evidence.url)
                                    }),
                                ),
                        )
                    })
                    .children(event.source_urls.iter().map(|url| evidence_row(url, url))),
            )
            .when(event.status != "dismissed", |view| {
                let analyze_id = id.clone();
                view.child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(if self.busy {
                            ui::key_off("analyze-event", "AI 核查分析")
                        } else {
                            ui::dyed("analyze-event", "AI 核查分析").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.run_cycle(Some(analyze_id.clone()), cx);
                                },
                            ))
                        })
                        .child(ui::key("dismiss-event", "移出时间线").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.request(Some(Update::Dismiss(id.clone())), cx);
                            },
                        ))),
                )
            })
    }
}

fn high_impact() -> gpui::Div {
    let t = ui::t();
    div()
        .flex_none()
        .px(px(8.))
        .py(px(2.))
        .rounded(px(8.))
        .bg(rgb(t.tint_signal))
        .text_color(rgb(t.signal_ink))
        .font_family(theme::MONO)
        .text_size(px(11.))
        .line_height(px(16.))
        .font_weight(gpui::FontWeight::BOLD)
        .child("高影响")
}

fn event_state(status: &str) -> (&'static str, u32) {
    let t = ui::t();
    match status {
        "waiting" => ("WAITING", t.status_pending),
        "analyzing" => ("ANALYZING", t.status_online),
        "completed" | "analyzed" => ("DONE", t.status_online),
        "failed" => ("ERROR", t.status_error),
        "dismissed" => ("DISMISSED", t.ink_3),
        _ => ("SCHEDULED", t.ink_3),
    }
}

fn short_time(event: &Event) -> String {
    DateTime::parse_from_rfc3339(&event.scheduled_at).map_or_else(
        |_| event.scheduled_at.clone(),
        |time| {
            time.with_timezone(&chrono::Local)
                .format("%m·%d %H:%M")
                .to_string()
        },
    )
}

impl Render for Timeline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let dismissed = ui::toggle_key(
            "timeline-dismissed",
            if self.show_dismissed {
                "隐藏已移出"
            } else {
                "显示已移出"
            },
            self.show_dismissed,
        )
        .px(px(12.));
        let list =
            div()
                .id("timeline-events")
                .w(px(320.))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(12.))
                .px(px(16.))
                .py(px(20.))
                .overflow_y_scroll()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_1().min_w_0().child(self.search.clone()))
                        .child(ui::key("timeline-search", "搜索").px(px(12.)).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.search_query =
                                    this.search.read(cx).text().trim().to_lowercase();
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .child(dismissed.on_click(cx.listener(|this, _, _, cx| {
                            this.show_dismissed = !this.show_dismissed;
                            cx.notify();
                        }))),
                )
                .children(
                    self.events
                        .iter()
                        .filter(|event| {
                            (self.show_dismissed || event.status != "dismissed")
                                && [&event.title, &event.category]
                                    .into_iter()
                                    .chain(&event.symbols)
                                    .any(|text| text.to_lowercase().contains(&self.search_query))
                        })
                        .map(|event| {
                            let id = event.id.clone();
                            let (word, color) = event_state(&event.status);
                            let item = if self.selected.as_deref() == Some(&id) {
                                ui::ticket_current(
                                    SharedString::from(format!("event-{id}")),
                                    Cat::Slate,
                                    short_time(event),
                                    event_impact(&event.impact),
                                    event.title.clone(),
                                )
                            } else {
                                ui::paper_link(SharedString::from(format!("event-{id}")))
                                    .min_h(px(48.))
                                    .px(px(10.))
                                    .py(px(6.))
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .when(event.status == "analyzing", |row| {
                                        row.child(ui::cat_square(Cat::Slate, 10.))
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(14.))
                                                    .line_height(px(20.))
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .child(event.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(8.))
                                                    .child(
                                                        div()
                                                            .flex_none()
                                                            .font_family(theme::MONO)
                                                            .text_size(px(11.))
                                                            .line_height(px(16.))
                                                            .text_color(rgb(t.ink_3))
                                                            .child(short_time(event)),
                                                    )
                                                    .when(event.impact == "high", |row| {
                                                        row.child(high_impact())
                                                    })
                                                    .child(div().flex_1())
                                                    .child(ui::status(word, color)),
                                            ),
                                    )
                                    .child(ui::chevron())
                            };
                            item.on_click(cx.listener(move |this, _, _, cx| {
                                this.selected = Some(id.clone());
                                this.adding = false;
                                cx.notify();
                            }))
                        }),
                );
        let mut content = div()
            .id("timeline-detail")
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
        if self.busy {
            content = content.child(ui::working("timeline-busy", "LOADING"));
        }
        if let Some(error) = self.error.clone() {
            content = content.child(ui::error(error));
        }
        if self.adding {
            content = content.child(self.form(cx));
        } else if let Some(event) = self
            .events
            .iter()
            .find(|event| Some(&event.id) == self.selected.as_ref())
        {
            content = content.child(self.detail(event, cx));
        } else {
            content = content.child(ui::empty("选择或新建一个事件"));
        }
        let new_event = if self.adding {
            ui::key("timeline-new", "新建事件")
        } else {
            ui::dyed("timeline-new", "新建事件")
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                ui::workbench_header(Cat::Slate, "交易 Timeline")
                    .child(if self.busy {
                        ui::key_off("timeline-discover", "AI 扫描发现")
                    } else {
                        ui::key("timeline-discover", "AI 扫描发现")
                            .on_click(cx.listener(|this, _, _, cx| this.run_cycle(None, cx)))
                    })
                    .child(
                        ui::key("timeline-reload", "刷新")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(new_event.on_click(cx.listener(|this, _, _, cx| {
                        this.adding = true;
                        cx.notify();
                    }))),
            )
            .child(div().flex_1().min_h_0().flex().child(list).child(content))
    }
}

fn events(state: &Value) -> Vec<Event> {
    let mut events: Vec<Event> = state["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|event| serde_json::from_value(event.clone()).ok())
        .collect();
    events.sort_by_key(|event| DateTime::parse_from_rfc3339(&event.scheduled_at).ok());
    events
}

fn manual_event(
    title: &str,
    time: &str,
    symbols: &str,
    thesis: &str,
    impact: Impact,
    now: i64,
) -> Result<Value, String> {
    let title = title.trim();
    if title.is_empty() || title.encode_utf16().count() > 180 {
        return Err("请输入 1–180 字符的事件标题。".into());
    }
    let scheduled_at = DateTime::parse_from_rfc3339(time.trim())
        .map_err(|_| "请输入包含偏移的计划时间，如 2026-11-27T21:30:00+08:00。")?
        .to_utc()
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    let symbols: Vec<_> = symbols
        .split([',', '，'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .take(20)
        .map(|item| item.chars().take(30).collect::<String>())
        .collect();
    Ok(json!({
        "id": format!("event-{}", uuid::Uuid::new_v4()), "title": title, "scheduledAt": scheduled_at,
        "timezone": "UTC", "timeConfirmed": true, "category": "手动事件", "impact": impact.id(),
        "symbols": symbols, "thesis": thesis.trim().chars().take(600).collect::<String>(),
        "rationale": "由用户手动加入时间线。", "searchQuery": "", "sourceUrls": [],
        "status": "scheduled", "analysis": null, "failureReason": null, "attempts": 0,
        "nextAttemptAt": null, "lastAttemptAt": null, "lease": null, "discoveredAt": now,
        "createdAt": now, "updatedAt": now
    }))
}

fn default_state(now: i64) -> Value {
    json!({
        "version": 3, "settings": {
            "watchlist": ["SPY", "QQQ", "BTC", "黄金", "原油", "USD/CNY"],
            "timezone": iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into()),
            "discoveryIntervalMinutes": 60, "analysisDelayMinutes": 10, "minimumImpact": "medium",
            "discoveryModel": null, "analysisModel": null
        },
        "events": [], "runs": [], "seenHeadlines": [], "discoveryLease": null,
        "lastDiscoveryAt": null, "nextDiscoveryAt": now, "lastError": null, "updatedAt": now
    })
}

fn event_time(event: &Event) -> String {
    DateTime::parse_from_rfc3339(&event.scheduled_at).map_or_else(
        |_| event.scheduled_at.clone(),
        |time| {
            time.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M %:z")
                .to_string()
        },
    )
}

fn event_impact(impact: &str) -> &'static str {
    match impact {
        "high" => Impact::High,
        "low" => Impact::Low,
        _ => Impact::Medium,
    }
    .label()
}

fn evidence_row(label: &str, link: &str) -> gpui::Div {
    let t = ui::t();
    let url = url::Url::parse(link).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    });
    div()
        .text_size(px(13.))
        .line_height(px(20.))
        .child(label.to_owned())
        .when_some(url, |view, url| {
            view.text_color(rgb(t.signal_ink))
                .underline()
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    cx.open_url(url.as_str())
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_event_preserves_instant_and_existing_timeline_state() {
        let mut state = json!({"version": 2, "events": [], "settings": {"watchlist": ["SPY"]}, "futureField": 42});
        let event = manual_event(
            "财报",
            "2026-11-27T21:30:00+08:00",
            "AAPL， MSFT",
            "营收",
            Impact::High,
            0,
        )
        .unwrap();
        assert_eq!(event["scheduledAt"], "2026-11-27T13:30:00.000Z");
        let id = Update::Add(event).apply(&mut state, 1).unwrap().unwrap();
        assert_eq!(state["version"], 2);
        assert_eq!(state["futureField"], 42);
        assert_eq!(state["events"][0]["symbols"], json!(["AAPL", "MSFT"]));
        Update::Dismiss(id).apply(&mut state, 2).unwrap();
        assert_eq!(state["events"][0]["status"], "dismissed");
        assert_eq!(state["events"][0]["updatedAt"], 2);
    }

    #[test]
    fn dismiss_cannot_remove_an_event_with_a_live_analysis_lease() {
        let mut state =
            json!({"events": [{"id": "a", "status": "analyzing", "lease": {"expiresAt": 100}}]});
        assert!(Update::Dismiss("a".into()).apply(&mut state, 99).is_err());
        assert_eq!(state["events"][0]["status"], "analyzing");
        assert!(Update::Dismiss("a".into()).apply(&mut state, 100).is_ok());
    }
}
