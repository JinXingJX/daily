//! Native Rust capability tools and AI pipelines for `daily.trading_timeline`.

use super::{
    completed, now_ms, parse_feed_items, parse_model_json, random_uuid_v4, req_str,
    strip_html_to_text, target_id, truncate_chars, FeedItem, WorkbenchContext,
};
use serde_json::{json, Value};
use std::collections::HashSet;

const STATE_KEY: &str = "timeline.state.v1";
const LEASE_KEY: &str = "timeline.automation.lock";
const BUSY_MSG: &str = "Timeline 正忙，请稍后重试。";
const MAX_EVENTS: usize = 300;
const MAX_RUNS: usize = 40;

const DEFAULT_FEEDS: &[(&str, &str)] = &[
    (
        "Reuters Business",
        "https://feeds.reuters.com/reuters/businessNews",
    ),
    ("Yahoo Finance", "https://finance.yahoo.com/news/rssindex"),
    (
        "CNBC Markets",
        "https://search.cnbc.com/rs/search/combinedcms/view.xml?partnerId=wrss01&id=100003114",
    ),
];

fn default_state(now: i64) -> Value {
    let sources: Vec<Value> = DEFAULT_FEEDS
        .iter()
        .enumerate()
        .map(|(idx, (name, url))| {
            json!({
                "id": format!("source-default-{}", idx + 1),
                "name": name,
                "url": url,
                "enabled": true,
                "lastFetchedAt": Value::Null,
                "lastError": Value::Null,
                "consecutiveFailures": 0,
                "retryAfter": Value::Null,
            })
        })
        .collect();
    json!({
        "version": 3,
        "events": [],
        "runs": [],
        "settings": {
            "enabled": true,
            "sources": sources,
            "watchlist": ["黄金", "原油", "美元", "美债", "A股", "港股", "比特币"],
        },
        "updatedAt": now,
    })
}

async fn load_state(ctx: &WorkbenchContext) -> Result<Value, String> {
    let raw = ctx.storage_get(STATE_KEY).await?;
    if raw.is_null() {
        Ok(default_state(now_ms()))
    } else if raw.is_object() {
        Ok(raw)
    } else {
        Err("Timeline storage format is invalid.".into())
    }
}

fn event_artifact(event: &Value) -> Value {
    json!({
        "viewId": "timeline.dashboard",
        "target": { "kind": "event", "id": event["id"] },
        "title": event["title"],
    })
}

fn extract_host(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    rest.split('/').next().unwrap_or(rest).to_owned()
}

fn enabled_source_urls(state: &Value) -> Vec<(String, String)> {
    let configured: Vec<(String, String)> = state["settings"]["sources"]
        .as_array()
        .map(|sources| {
            sources
                .iter()
                .filter(|source| source["enabled"] != false)
                .filter_map(|source| {
                    let url = source["url"].as_str()?.trim();
                    if url.starts_with("http://") || url.starts_with("https://") {
                        Some((
                            source["name"].as_str().unwrap_or("Feed").to_owned(),
                            url.to_owned(),
                        ))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    if configured.is_empty() {
        DEFAULT_FEEDS
            .iter()
            .map(|(name, url)| ((*name).to_owned(), (*url).to_owned()))
            .collect()
    } else {
        configured
    }
}

async fn fetch_headlines(ctx: &WorkbenchContext, state: &Value) -> (Vec<FeedItem>, Vec<String>) {
    let sources = enabled_source_urls(state);
    let mut items = Vec::new();
    let mut errors = Vec::new();
    let mut seen_urls = HashSet::new();
    for (name, url) in sources.into_iter().take(6) {
        match ctx
            .rpc("network.fetch", json!({ "url": url, "timeoutMs": 15_000 }))
            .await
        {
            Ok(page) if page["ok"] == true => {
                let text = page["text"].as_str().unwrap_or("");
                for item in parse_feed_items(text, 15) {
                    if seen_urls.insert(item.url.clone()) {
                        items.push(item);
                    }
                }
            }
            Ok(page) => {
                errors.push(format!(
                    "{name}: HTTP {}",
                    page["status"].as_u64().unwrap_or(0)
                ));
            }
            Err(error) => {
                errors.push(format!("{name}: {error}"));
            }
        }
    }
    items.truncate(40);
    (items, errors)
}

async fn run_discovery(ctx: &mut WorkbenchContext) -> Result<Value, String> {
    let initial = load_state(ctx).await?;
    if initial["runs"].as_array().is_some_and(|runs| {
        runs.iter()
            .any(|run| run["owner"] == ctx.task_id && run["status"] == "completed")
    }) {
        let discovered: Vec<Value> = initial["events"]
            .as_array()
            .into_iter()
            .flatten()
            .take(20)
            .map(|e| json!({ "id": e["id"], "title": e["title"] }))
            .collect();
        return Ok(completed(json!({
            "discovered": discovered,
            "artifact": { "viewId": "timeline.dashboard", "target": { "kind": "feed", "id": "market" }, "title": "市场动态" },
        })));
    }

    ctx.update_progress(json!({ "message": "正在抓取配置的市场数据源…" }))
        .await?;
    let (headlines, fetch_errors) = fetch_headlines(ctx, &initial).await;
    if headlines.is_empty() {
        let detail = if fetch_errors.is_empty() {
            "未获取到可用新闻条目。".to_owned()
        } else {
            format!("未能抓取市场数据源：{}", fetch_errors.join("；"))
        };
        return Err(detail);
    }

    let watchlist = initial["settings"]["watchlist"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let existing_titles: Vec<&str> = initial["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["title"].as_str())
        .take(30)
        .collect();
    let feed_digest: String = headlines
        .iter()
        .enumerate()
        .map(|(i, item)| {
            format!(
                "{}. [{}] {} | {} | {}",
                i + 1,
                item.published,
                item.title,
                item.url,
                item.summary
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    ctx.update_progress(
        json!({ "message": format!("已抓取 {} 条新闻，正在识别高影响事件…", headlines.len()) }),
    )
    .await?;
    let response = ctx
        .journaled_call(
            "timeline-discovery-v1",
            "model.invoke",
            json!({
                "system": "你是金融市场事件研究助手。仅从提供的新闻条目中提取高影响或中影响市场事件，严禁编造 URL 或事实。严格输出 JSON：{\"events\":[{\"title\":\"事件标题\",\"scheduledAt\":\"ISO-8601时间或空串\",\"category\":\"macro|earnings|policy|industry|crypto|geopolitics\",\"impact\":\"high|medium|low\",\"symbols\":[\"SPY\"],\"thesis\":\"关注点与市场逻辑\",\"sourceUrls\":[\"必须来自输入新闻的精确URL\"]}]}，最多返回 6 条去重后的新事件。",
                "prompt": format!(
                    "关注列表：{watchlist}\n已有事件（避免重复）：{}\n\n最新新闻条目：\n{feed_digest}",
                    existing_titles.join("；")
                ),
                "maxOutputTokens": 4000,
                "temperature": 0.2,
            }),
        )
        .await?;
    let parsed = parse_model_json(response["text"].as_str().unwrap_or(""))?;
    let allowed_urls: HashSet<String> = headlines.iter().map(|h| h.url.clone()).collect();
    let raw_events = parsed["events"].as_array().cloned().unwrap_or_default();

    let mut added_events = Vec::new();
    ctx.with_storage_lease(LEASE_KEY, 30_000, BUSY_MSG, || async {
        let mut state = load_state(ctx).await?;
        let now = now_ms();
        let now_iso = format!("{}T00:00:00Z", super::ymd_from_unix_secs(super::now_secs()));
        if !state["events"].is_array() {
            state["events"] = json!([]);
        }
        let existing_keys: HashSet<String> = state["events"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e["title"].as_str().map(|s| s.trim().to_lowercase()))
            .collect();
        let events = state["events"]
            .as_array_mut()
            .ok_or("Timeline events list is invalid.")?;
        for candidate in raw_events.into_iter().take(8) {
            if events.len() >= MAX_EVENTS {
                break;
            }
            let Some(title) = candidate["title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if existing_keys.contains(&title.to_lowercase()) {
                continue;
            }
            let urls: Vec<Value> = candidate["sourceUrls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|url| allowed_urls.contains(*url))
                .map(|url| json!(url))
                .collect();
            if urls.is_empty() {
                continue;
            }
            let scheduled = candidate["scheduledAt"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&now_iso);
            let impact = match candidate["impact"].as_str() {
                Some("high") => "high",
                Some("low") => "low",
                _ => "medium",
            };
            let category = candidate["category"].as_str().unwrap_or("macro");
            let symbols: Vec<Value> = candidate["symbols"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(8)
                .map(|s| json!(s))
                .collect();
            let thesis = candidate["thesis"].as_str().unwrap_or("");
            let id = format!("evt-{}", random_uuid_v4());
            let record = json!({
                "id": id,
                "title": title,
                "scheduledAt": scheduled,
                "category": category,
                "impact": impact,
                "status": "upcoming",
                "symbols": symbols,
                "thesis": thesis,
                "rationale": "",
                "sourceUrls": urls,
                "createdAt": now,
                "updatedAt": now,
                "lease": Value::Null,
                "analysis": Value::Null,
                "failureReason": Value::Null,
            });
            added_events.push(json!({ "id": record["id"], "title": record["title"] }));
            events.push(record);
        }
        if !state["runs"].is_array() {
            state["runs"] = json!([]);
        }
        if let Some(runs) = state["runs"].as_array_mut() {
            runs.insert(
                0,
                json!({
                    "id": format!("run-{}", ctx.task_id),
                    "owner": ctx.task_id,
                    "kind": "discovery",
                    "status": "completed",
                    "message": format!("扫描完成，新增 {} 条市场事件。", added_events.len()),
                    "completedAt": now,
                }),
            );
            runs.truncate(MAX_RUNS);
        }
        state["updatedAt"] = json!(now);
        ctx.storage_set(STATE_KEY, state).await
    })
    .await?;

    Ok(completed(json!({
        "discovered": added_events,
        "artifact": { "viewId": "timeline.dashboard", "target": { "kind": "feed", "id": "market" }, "title": "市场动态" },
    })))
}

async fn run_event_analysis(ctx: &mut WorkbenchContext, event_id: &str) -> Result<Value, String> {
    let state = load_state(ctx).await?;
    let event = state["events"]
        .as_array()
        .and_then(|list| list.iter().find(|item| item["id"] == event_id))
        .cloned()
        .ok_or("This market event is unavailable.")?;

    ctx.update_progress(json!({
        "message": format!("正在核查「{}」的来源证据…", event["title"].as_str().unwrap_or(event_id))
    }))
    .await?;

    let mut evidence_docs = Vec::new();
    let mut verified_urls = HashSet::new();
    for url in event["sourceUrls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(5)
    {
        verified_urls.insert(url.to_owned());
        if let Ok(page) = ctx
            .rpc("network.fetch", json!({ "url": url, "timeoutMs": 15_000 }))
            .await
        {
            if page["ok"] == true {
                let text = truncate_chars(
                    &strip_html_to_text(page["text"].as_str().unwrap_or("")),
                    5_000,
                );
                evidence_docs.push(format!("URL: {url}\nExcerpt: {text}"));
            }
        }
    }
    if evidence_docs.is_empty() {
        let (headlines, _) = fetch_headlines(ctx, &state).await;
        for item in headlines.into_iter().take(12) {
            verified_urls.insert(item.url.clone());
            evidence_docs.push(format!(
                "URL: {}\nTitle: {}\nSummary: {}",
                item.url, item.title, item.summary
            ));
        }
    }

    ctx.update_progress(json!({ "message": "正在生成结构化影响分析…" }))
        .await?;
    let response = ctx
        .journaled_call(
            &format!("timeline-analyze-{event_id}"),
            "model.invoke",
            json!({
                "system": "你是交易事件影响分析师。严格依据给定证据分析市场事件，严禁编造数字或 URL。输出严格 JSON：{\"summary\":\"客观结论摘要\",\"marketReaction\":\"观察到的市场反应与缺口说明\",\"verdict\":\"bullish|bearish|mixed|neutral\",\"confidence\":60,\"affectedAssets\":[{\"symbol\":\"SPY\",\"direction\":\"up|down|mixed\",\"note\":\"逻辑\"}],\"scenarios\":[{\"name\":\"基准情景\",\"probability\":60,\"description\":\"推演\"}],\"evidence\":[{\"title\":\"来源标题\",\"url\":\"必须是输入中出现过的精确URL\"}]}。",
                "prompt": format!(
                    "事件：{}\n时间：{}\n类别：{}\n标的：{}\n事前假设：{}\n\n核查材料：\n{}",
                    event["title"].as_str().unwrap_or(""),
                    event["scheduledAt"].as_str().unwrap_or(""),
                    event["category"].as_str().unwrap_or(""),
                    event["symbols"],
                    event["thesis"].as_str().unwrap_or(""),
                    if evidence_docs.is_empty() {
                        "无外部抓取页面，请基于已有假设明确标出证据缺口。".to_owned()
                    } else {
                        evidence_docs.join("\n\n---\n\n")
                    }
                ),
                "maxOutputTokens": 4000,
                "temperature": 0.2,
            }),
        )
        .await?;
    let parsed = parse_model_json(response["text"].as_str().unwrap_or(""))?;
    let summary = parsed["summary"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("Analysis summary is missing.")?;
    let market_reaction = parsed["marketReaction"].as_str().unwrap_or("");
    let verdict = parsed["verdict"]
        .as_str()
        .filter(|v| matches!(*v, "bullish" | "bearish" | "mixed" | "neutral"))
        .unwrap_or("neutral");
    let confidence = parsed["confidence"]
        .as_f64()
        .unwrap_or(50.0)
        .clamp(0.0, 100.0);
    let evidence: Vec<Value> = parsed["evidence"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let url = item["url"].as_str()?;
            if !verified_urls.is_empty() && !verified_urls.contains(url) {
                return None;
            }
            Some(json!({
                "title": item["title"].as_str().unwrap_or(url),
                "url": url,
                "source": extract_host(url),
                "publishedAt": "",
            }))
        })
        .collect();

    let updated_event = ctx
        .with_storage_lease(LEASE_KEY, 30_000, BUSY_MSG, || async {
            let mut latest = load_state(ctx).await?;
            let now = now_ms();
            let analysis = json!({
                "operationId": ctx.task_id,
                "summary": summary,
                "marketReaction": market_reaction,
                "verdict": verdict,
                "confidence": confidence,
                "affectedAssets": parsed["affectedAssets"].as_array().cloned().unwrap_or_default(),
                "scenarios": parsed["scenarios"].as_array().cloned().unwrap_or_default(),
                "evidence": evidence,
                "completedAt": now,
            });
            let target = latest["events"]
                .as_array_mut()
                .and_then(|list| list.iter_mut().find(|item| item["id"] == event_id))
                .ok_or("This market event is unavailable.")?;
            target["analysis"] = analysis;
            target["status"] = json!("analyzed");
            target["failureReason"] = Value::Null;
            target["lease"] = Value::Null;
            target["updatedAt"] = json!(now);
            let snapshot = target.clone();
            if !latest["runs"].is_array() {
                latest["runs"] = json!([]);
            }
            if let Some(runs) = latest["runs"].as_array_mut() {
                runs.insert(
                    0,
                    json!({
                        "id": format!("run-{}", ctx.task_id),
                        "owner": ctx.task_id,
                        "kind": "analysis",
                        "eventId": event_id,
                        "status": "completed",
                        "message": "事件影响分析已更新。",
                        "completedAt": now,
                    }),
                );
                runs.truncate(MAX_RUNS);
            }
            latest["updatedAt"] = json!(now);
            ctx.storage_set(STATE_KEY, latest).await?;
            Ok(snapshot)
        })
        .await?;

    Ok(completed(json!({
        "status": updated_event["status"],
        "message": "事件影响分析已更新。",
        "analysis": updated_event["analysis"],
        "artifact": event_artifact(&updated_event),
    })))
}

pub(crate) async fn call_tool(
    ctx: &mut WorkbenchContext,
    tool_id: &str,
    args: &Value,
) -> Result<Value, String> {
    match tool_id {
        "search_events" => {
            let query = args["query"].as_str().unwrap_or("").to_lowercase();
            let cursor = args["cursor"].as_u64().unwrap_or(0) as usize;
            let state = load_state(ctx).await?;
            let matched: Vec<Value> = state["events"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|event| {
                    if query.is_empty() {
                        return true;
                    }
                    let symbols = event["symbols"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    let hay = format!(
                        "{} {} {}",
                        event["title"].as_str().unwrap_or(""),
                        event["category"].as_str().unwrap_or(""),
                        symbols
                    )
                    .to_lowercase();
                    hay.contains(&query)
                })
                .cloned()
                .collect();
            let items: Vec<Value> = matched
                .iter()
                .skip(cursor)
                .take(25)
                .map(|event| {
                    json!({
                        "id": event["id"],
                        "title": event["title"],
                        "scheduledAt": event["scheduledAt"],
                        "status": event["status"],
                        "revision": event["updatedAt"],
                    })
                })
                .collect();
            let next_cursor = (cursor + 25 < matched.len()).then_some(cursor + 25);
            Ok(completed(json!({
                "items": items,
                "nextCursor": next_cursor,
            })))
        }
        "read_event" => {
            let id = target_id(args)?;
            let state = load_state(ctx).await?;
            let mut event = state["events"]
                .as_array()
                .and_then(|list| list.iter().find(|item| item["id"] == id))
                .cloned()
                .ok_or("This market event is unavailable.")?;
            event["revision"] = event["updatedAt"].clone();
            Ok(completed(event))
        }
        "save_analysis" => {
            let id = target_id(args)?;
            let summary = req_str(args, "summary")?;
            let market_reaction = req_str(args, "marketReaction")?;
            let verdict = match args["verdict"].as_str() {
                Some(v @ ("bullish" | "bearish" | "mixed" | "neutral")) => v,
                _ => return Err("Invalid analysis verdict.".into()),
            };
            let confidence = args["confidence"]
                .as_f64()
                .ok_or("Missing tool argument confidence.")?
                .clamp(0.0, 100.0);
            let expected_revision = args["revision"]
                .as_i64()
                .ok_or("Missing tool argument revision.")?;
            let raw_evidence = args["evidence"]
                .as_array()
                .ok_or("Missing tool argument evidence.")?;
            if raw_evidence.is_empty() {
                return Err("Analysis needs evidence from the event's verified sources.".into());
            }

            let saved = ctx
                .with_storage_lease(LEASE_KEY, 30_000, BUSY_MSG, || async {
                    let mut state = load_state(ctx).await?;
                    let now = now_ms();
                    let event = state["events"]
                        .as_array_mut()
                        .and_then(|list| list.iter_mut().find(|item| item["id"] == id))
                        .ok_or("This market event is unavailable.")?;
                    if event["analysis"]["operationId"] == ctx.task_id {
                        return Ok(event.clone());
                    }
                    let current_rev = event["updatedAt"].as_i64().unwrap_or(0);
                    if current_rev != expected_revision || !event["lease"].is_null() {
                        return Err(format!(
                            "The event changed. Current revision is {current_rev}."
                        ));
                    }
                    let mut known_urls = HashSet::new();
                    for url in event["sourceUrls"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        known_urls.insert(url.to_owned());
                    }
                    for ev in event["analysis"]["evidence"]
                        .as_array()
                        .into_iter()
                        .flatten()
                    {
                        if let Some(url) = ev["url"].as_str() {
                            known_urls.insert(url.to_owned());
                        }
                    }
                    let mut normalized_evidence = Vec::new();
                    for item in raw_evidence {
                        let url = item["url"]
                            .as_str()
                            .filter(|u| known_urls.contains(*u))
                            .ok_or("Analysis needs evidence from the event's verified sources.")?;
                        let title = item["title"].as_str().unwrap_or(url);
                        normalized_evidence.push(json!({
                            "title": title,
                            "url": url,
                            "source": extract_host(url),
                            "publishedAt": "",
                        }));
                    }
                    event["updatedAt"] = json!(now);
                    event["status"] = json!("analyzed");
                    event["analysis"] = json!({
                        "operationId": ctx.task_id,
                        "summary": summary,
                        "marketReaction": market_reaction,
                        "verdict": verdict,
                        "confidence": confidence,
                        "affectedAssets": [],
                        "scenarios": [],
                        "evidence": normalized_evidence,
                        "completedAt": now,
                    });
                    let snapshot = event.clone();
                    state["updatedAt"] = json!(now);
                    ctx.storage_set(STATE_KEY, state).await?;
                    Ok(snapshot)
                })
                .await?;
            Ok(completed(json!({
                "id": id,
                "artifact": event_artifact(&saved),
            })))
        }
        "start_discovery" => run_discovery(ctx).await,
        "analyze_event" => {
            let id = target_id(args)?;
            run_event_analysis(ctx, id).await
        }
        _ => Err(format!("Unknown timeline tool '{tool_id}'.")),
    }
}

pub(crate) async fn run_task(
    ctx: &mut WorkbenchContext,
    kind: &str,
    input: &Value,
) -> Result<Value, String> {
    match kind {
        "timeline.cycle" => {
            if let Some(event_id) = input["options"]["analyzeEventId"]
                .as_str()
                .or_else(|| input["analyzeEventId"].as_str())
            {
                run_event_analysis(ctx, event_id).await
            } else {
                run_discovery(ctx).await
            }
        }
        _ => Err(format!("Unknown timeline task kind '{kind}'.")),
    }
}
