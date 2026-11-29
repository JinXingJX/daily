//! Native Rust workbench manifests, embedded skills, capability tool handlers,
//! and durable AI workflow pipelines for the 4 built-in Daily workbenches
//! (`daily.writer`, `daily.trading_timeline`, `local.daily_journal`, `daily.short_drama`).

pub(crate) mod journal;
pub(crate) mod short_drama;
pub(crate) mod timeline;
pub(crate) mod writer;

#[cfg(test)]
mod tests;

use crate::plugins::types::PluginContributions;
use crate::runtime::commands::plugins::{plugin_host_rpc, PluginHostRpcInput};
use crate::runtime::context::RuntimeContext;
use serde_json::{json, Value};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) const WRITER_ID: &str = "daily.writer";
pub(crate) const TIMELINE_ID: &str = "daily.trading_timeline";
pub(crate) const JOURNAL_ID: &str = "local.daily_journal";
pub(crate) const SHORT_DRAMA_ID: &str = "daily.short_drama";

const WRITER_CONTRIBUTES_JSON: &str =
    include_str!("../../../defaults/workbenches/writer.contributes.json");
const TIMELINE_CONTRIBUTES_JSON: &str =
    include_str!("../../../defaults/workbenches/timeline.contributes.json");
const JOURNAL_CONTRIBUTES_JSON: &str =
    include_str!("../../../defaults/workbenches/journal.contributes.json");
const SHORT_DRAMA_CONTRIBUTES_JSON: &str =
    include_str!("../../../defaults/workbenches/short_drama.contributes.json");

const WRITER_SKILL_MD: &str = include_str!("../../../defaults/workbenches/writer.skill.md");
const TIMELINE_SKILL_MD: &str = include_str!("../../../defaults/workbenches/timeline.skill.md");
const JOURNAL_SKILL_MD: &str = include_str!("../../../defaults/workbenches/journal.skill.md");
const SHORT_DRAMA_SKILL_MD: &str =
    include_str!("../../../defaults/workbenches/short_drama.skill.md");

pub(crate) fn is_native_workbench(plugin_id: &str) -> bool {
    matches!(
        plugin_id,
        WRITER_ID | TIMELINE_ID | JOURNAL_ID | SHORT_DRAMA_ID
    )
}

pub(crate) fn manifest_contributions(plugin_id: &str) -> Option<PluginContributions> {
    static WRITER: OnceLock<PluginContributions> = OnceLock::new();
    static TIMELINE: OnceLock<PluginContributions> = OnceLock::new();
    static JOURNAL: OnceLock<PluginContributions> = OnceLock::new();
    static SHORT_DRAMA: OnceLock<PluginContributions> = OnceLock::new();

    match plugin_id {
        WRITER_ID => Some(
            WRITER
                .get_or_init(|| parse_contributes(WRITER_CONTRIBUTES_JSON, WRITER_ID))
                .clone(),
        ),
        TIMELINE_ID => Some(
            TIMELINE
                .get_or_init(|| parse_contributes(TIMELINE_CONTRIBUTES_JSON, TIMELINE_ID))
                .clone(),
        ),
        JOURNAL_ID => Some(
            JOURNAL
                .get_or_init(|| parse_contributes(JOURNAL_CONTRIBUTES_JSON, JOURNAL_ID))
                .clone(),
        ),
        SHORT_DRAMA_ID => Some(
            SHORT_DRAMA
                .get_or_init(|| parse_contributes(SHORT_DRAMA_CONTRIBUTES_JSON, SHORT_DRAMA_ID))
                .clone(),
        ),
        _ => None,
    }
}

fn parse_contributes(raw: &str, plugin_id: &str) -> PluginContributions {
    serde_json::from_str(raw)
        .unwrap_or_else(|error| panic!("Invalid embedded contributes for {plugin_id}: {error}"))
}

pub(crate) fn skill_markdown(plugin_id: &str, skill_id: &str) -> Option<&'static str> {
    match (plugin_id, skill_id) {
        (WRITER_ID, "manuscript-workflow") => Some(WRITER_SKILL_MD),
        (TIMELINE_ID, "market-evidence") => Some(TIMELINE_SKILL_MD),
        (JOURNAL_ID, "journal-editor") => Some(JOURNAL_SKILL_MD),
        (SHORT_DRAMA_ID, "short-drama-production") => Some(SHORT_DRAMA_SKILL_MD),
        _ => None,
    }
}

pub(crate) fn task_kinds(plugin_id: &str) -> &'static [&'static str] {
    match plugin_id {
        WRITER_ID => &["daily.capability", "writer.assistant"],
        TIMELINE_ID => &["daily.capability", "timeline.cycle"],
        JOURNAL_ID => &[
            "daily.capability",
            "journal.summary",
            "journal.social",
            "journal.todos",
            "journal.source",
            "journal.image",
        ],
        SHORT_DRAMA_ID => &["daily.capability", "studio.job", "studio.production"],
        _ => &[],
    }
}

/// Execution context bound to one claimed durable task for a built-in workbench.
pub(crate) struct WorkbenchContext {
    pub(crate) app: RuntimeContext,
    pub(crate) plugin_id: String,
    pub(crate) task_id: String,
    pub(crate) lease_token: String,
    pub(crate) created_at: u64,
    pub(crate) checkpoint: Value,
}

impl WorkbenchContext {
    pub(crate) async fn rpc(&self, method: &str, payload: Value) -> Result<Value, String> {
        Box::pin(plugin_host_rpc(
            self.app.clone(),
            PluginHostRpcInput {
                plugin_id: self.plugin_id.clone(),
                method: method.into(),
                payload,
            },
            &self.app.store,
        ))
        .await
        .map_err(|error| error.to_string())
    }

    /// Executes an external operation (`model.invoke`, `image.generate`, etc.) through the
    /// durable task journal so retries never duplicate completed or uncertain paid calls.
    pub(crate) async fn journaled_call(
        &self,
        operation_key: &str,
        method: &str,
        payload: Value,
    ) -> Result<Value, String> {
        loop {
            let outcome = self
                .rpc(
                    "tasks.call",
                    json!({
                        "taskId": self.task_id,
                        "leaseToken": self.lease_token,
                        "operationKey": operation_key,
                        "method": method,
                        "payload": payload,
                    }),
                )
                .await?;
            match outcome["status"].as_str() {
                Some("completed") => return Ok(outcome["result"].clone()),
                Some("running") => tokio::time::sleep(Duration::from_millis(200)).await,
                _ => {
                    return Err(outcome["error"]
                        .as_str()
                        .unwrap_or("Task operation was interrupted.")
                        .to_owned())
                }
            }
        }
    }

    pub(crate) async fn update_progress(&self, progress: Value) -> Result<(), String> {
        self.rpc(
            "tasks.update",
            json!({
                "taskId": self.task_id,
                "leaseToken": self.lease_token,
                "progress": progress,
            }),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn update_checkpoint(&mut self, checkpoint: Value) -> Result<(), String> {
        self.rpc(
            "tasks.update",
            json!({
                "taskId": self.task_id,
                "leaseToken": self.lease_token,
                "checkpoint": checkpoint,
            }),
        )
        .await?;
        self.checkpoint = checkpoint;
        Ok(())
    }

    pub(crate) async fn read_optional_text(&self, path: &str) -> Result<Option<String>, String> {
        let value = self
            .rpc(
                "plugin.files.readText",
                json!({ "path": path, "allowMissing": true }),
            )
            .await?;
        Ok(value["content"].as_str().map(str::to_owned))
    }

    pub(crate) async fn read_json(&self, path: &str) -> Result<Value, String> {
        let value = self
            .rpc("plugin.files.readText", json!({ "path": path }))
            .await?;
        let raw = value["content"]
            .as_str()
            .ok_or_else(|| format!("Missing text content for {path}."))?;
        serde_json::from_str(raw).map_err(|error| format!("{path}: {error}"))
    }

    pub(crate) async fn write_text(&self, path: &str, content: &str) -> Result<(), String> {
        self.rpc(
            "plugin.files.writeText",
            json!({ "path": path, "content": content }),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn remove_file(&self, path: &str) -> Result<(), String> {
        self.rpc("plugin.files.remove", json!({ "path": path }))
            .await?;
        Ok(())
    }

    pub(crate) async fn list_dir(&self, path: &str) -> Result<Vec<Value>, String> {
        let value = self
            .rpc("plugin.files.list", json!({ "path": path }))
            .await?;
        Ok(value["entries"].as_array().cloned().unwrap_or_default())
    }

    pub(crate) async fn storage_get(&self, key: &str) -> Result<Value, String> {
        let mut value = self.rpc("storage.get", json!({ "key": key })).await?;
        Ok(value["value"].take())
    }

    pub(crate) async fn storage_set(&self, key: &str, value: Value) -> Result<(), String> {
        self.rpc("storage.set", json!({ "key": key, "value": value }))
            .await?;
        Ok(())
    }

    pub(crate) async fn storage_list(&self) -> Result<serde_json::Map<String, Value>, String> {
        let value = self.rpc("storage.list", json!({})).await?;
        Ok(value.as_object().cloned().unwrap_or_default())
    }

    pub(crate) async fn compare_and_swap(
        &self,
        key: &str,
        expected: Value,
        value: Option<Value>,
    ) -> Result<bool, String> {
        let payload = match value {
            Some(value) => json!({ "key": key, "expected": expected, "value": value }),
            None => json!({ "key": key, "expected": expected, "remove": true }),
        };
        let result = self.rpc("storage.compareAndSwap", payload).await?;
        Ok(result["swapped"] == true)
    }

    pub(crate) async fn with_storage_lease<T, Fut>(
        &self,
        key: &str,
        duration_ms: i64,
        busy_message: &str,
        action: impl FnOnce() -> Fut,
    ) -> Result<T, String>
    where
        Fut: std::future::Future<Output = Result<T, String>>,
    {
        let delays = [0_u64, 60, 150, 350, 750];
        let mut acquired_lease = None;
        for delay in delays {
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            let previous = self.storage_get(key).await?;
            let now = now_ms();
            if previous["expiresAt"]
                .as_i64()
                .is_some_and(|expires| expires > now)
            {
                continue;
            }
            let lease = json!({ "owner": random_uuid_v4(), "expiresAt": now + duration_ms });
            if self
                .compare_and_swap(key, previous, Some(lease.clone()))
                .await?
            {
                acquired_lease = Some(lease);
                break;
            }
        }
        let Some(lease) = acquired_lease else {
            return Err(busy_message.to_owned());
        };
        let outcome = action().await;
        let _ = self.compare_and_swap(key, lease, None).await;
        outcome
    }
}

pub(crate) async fn execute_claim(
    app: RuntimeContext,
    owner: String,
    claim: Value,
) -> Result<Value, String> {
    let task_id = claim["task"]["id"]
        .as_str()
        .ok_or("Claimed task is missing id.")?
        .to_owned();
    let lease_token = claim["leaseToken"]
        .as_str()
        .ok_or("Claimed task is missing lease token.")?
        .to_owned();
    let kind = claim["task"]["kind"]
        .as_str()
        .ok_or("Claimed task is missing kind.")?
        .to_owned();
    let created_at = claim["task"]["createdAt"].as_u64().unwrap_or_else(now_secs);
    let input = claim["input"].clone();
    let mut ctx = WorkbenchContext {
        app,
        plugin_id: owner.clone(),
        task_id,
        lease_token,
        created_at,
        checkpoint: claim["checkpoint"].clone(),
    };

    if kind == "daily.capability" {
        let tool_id = input["toolId"]
            .as_str()
            .ok_or("Capability task is missing toolId.")?;
        let args = input.get("args").cloned().unwrap_or_else(|| json!({}));
        let result = match owner.as_str() {
            JOURNAL_ID => Box::pin(journal::call_tool(&mut ctx, tool_id, &args)).await?,
            WRITER_ID => Box::pin(writer::call_tool(&mut ctx, tool_id, &args)).await?,
            TIMELINE_ID => Box::pin(timeline::call_tool(&mut ctx, tool_id, &args)).await?,
            SHORT_DRAMA_ID => Box::pin(short_drama::call_tool(&mut ctx, tool_id, &args)).await?,
            _ => return Err(format!("Unsupported built-in workbench '{owner}'.")),
        };
        return Ok(normalize_outcome(result));
    }

    let result = match owner.as_str() {
        JOURNAL_ID => Box::pin(journal::run_task(&mut ctx, &kind, &input)).await?,
        WRITER_ID => Box::pin(writer::run_task(&mut ctx, &kind, &input)).await?,
        TIMELINE_ID => Box::pin(timeline::run_task(&mut ctx, &kind, &input)).await?,
        SHORT_DRAMA_ID => Box::pin(short_drama::run_task(&mut ctx, &kind, &input)).await?,
        _ => return Err(format!("Unsupported built-in workbench '{owner}'.")),
    };
    Ok(normalize_outcome(result))
}

fn normalize_outcome(value: Value) -> Value {
    if matches!(
        value.get("status").and_then(Value::as_str),
        Some("completed" | "waiting_input" | "failed" | "cancelled")
    ) {
        value
    } else {
        json!({ "status": "completed", "result": value })
    }
}

pub(crate) fn completed(result: Value) -> Value {
    json!({ "status": "completed", "result": result })
}

pub(crate) fn target_id(args: &Value) -> Result<&str, String> {
    args.get("target")
        .and_then(|target| target.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Select a plugin object.".to_owned())
}

pub(crate) fn req_str<'a>(args: &'a Value, field: &str) -> Result<&'a str, String> {
    args.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("Missing tool argument {field}."))
}

pub(crate) fn valid_component(id: &str) -> bool {
    !id.is_empty()
        && id.encode_utf16().count() <= 128
        && id != "."
        && id != ".."
        && !id.contains(['/', '\\', ':'])
        && !id.chars().any(char::is_control)
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub(crate) fn random_uuid_v4() -> String {
    let mut bytes = [0_u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// Converts Unix seconds into `YYYY-MM-DD` (UTC) using Howard Hinnant's civil-from-days formula.
pub(crate) fn ymd_from_unix_secs(unix_secs: u64) -> String {
    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

/// Validates a strict `YYYY-MM-DD` calendar date including leap years.
pub(crate) fn is_valid_ymd(date: &str) -> bool {
    let bytes = date.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let Ok(year) = date[0..4].parse::<i32>() else {
        return false;
    };
    let Ok(month) = date[5..7].parse::<u32>() else {
        return false;
    };
    let Ok(day) = date[8..10].parse::<u32>() else {
        return false;
    };
    if !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    day <= max_day
}

/// Parses a JSON object or array returned by a model, tolerating fenced markdown blocks.
pub(crate) fn parse_model_json(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```JSON"))
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|rest| rest.trim().strip_suffix("```").unwrap_or(rest).trim())
        .unwrap_or(trimmed);
    if let Ok(value) = serde_json::from_str::<Value>(stripped) {
        return Ok(value);
    }
    // Fallback: locate outermost JSON object when the model included brief prose.
    if let (Some(start), Some(end)) = (stripped.find('{'), stripped.rfind('}')) {
        if start < end {
            if let Ok(value) = serde_json::from_str::<Value>(&stripped[start..=end]) {
                return Ok(value);
            }
        }
    }
    Err("The model returned invalid JSON. Run again.".into())
}

/// Strips script/style/svg blocks and HTML tags into plain readable text.
pub(crate) fn strip_html_to_text(html: &str) -> String {
    let mut cleaned = html.to_owned();
    for tag in ["script", "style", "noscript", "svg"] {
        loop {
            let lower = cleaned.to_ascii_lowercase();
            let open = format!("<{tag}");
            let Some(start) = lower.find(&open) else {
                break;
            };
            let close = format!("</{tag}>");
            let end = lower[start..]
                .find(&close)
                .map(|offset| start + offset + close.len())
                .unwrap_or(cleaned.len());
            cleaned.replace_range(start..end, " ");
        }
    }
    let mut out = String::with_capacity(cleaned.len().min(65_536));
    let mut in_tag = false;
    for ch in cleaned.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    decode_xml_entities(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn decode_xml_entities(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

#[derive(Clone, Debug)]
pub(crate) struct FeedItem {
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) published: String,
    pub(crate) summary: String,
}

/// Minimal RSS `<item>` and Atom `<entry>` XML parser with zero external crate dependencies.
pub(crate) fn parse_feed_items(xml: &str, limit: usize) -> Vec<FeedItem> {
    let mut items = Vec::new();
    for block_tag in ["item", "entry"] {
        let mut cursor = xml;
        let open_needle = format!("<{block_tag}");
        let close_needle = format!("</{block_tag}>");
        while items.len() < limit {
            let Some(start) = find_case_insensitive(cursor, &open_needle) else {
                break;
            };
            let after_open = &cursor[start + open_needle.len()..];
            let Some(gt) = after_open.find('>') else {
                break;
            };
            let body_start = &after_open[gt + 1..];
            let Some(end) = find_case_insensitive(body_start, &close_needle) else {
                break;
            };
            let block = &body_start[..end];
            cursor = &body_start[end + close_needle.len()..];

            let title = extract_xml_tag(block, "title")
                .map(|raw| strip_html_to_text(&unwrap_cdata(&raw)))
                .unwrap_or_default();
            let url = extract_xml_tag(block, "link")
                .map(|raw| decode_xml_entities(unwrap_cdata(&raw).trim()))
                .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
                .or_else(|| extract_atom_href(block))
                .unwrap_or_default();
            if title.is_empty() || url.is_empty() {
                continue;
            }
            let published = extract_xml_tag(block, "pubDate")
                .or_else(|| extract_xml_tag(block, "published"))
                .or_else(|| extract_xml_tag(block, "updated"))
                .map(|raw| unwrap_cdata(&raw).trim().to_owned())
                .unwrap_or_default();
            let summary = extract_xml_tag(block, "description")
                .or_else(|| extract_xml_tag(block, "summary"))
                .map(|raw| {
                    strip_html_to_text(&unwrap_cdata(&raw))
                        .chars()
                        .take(360)
                        .collect()
                })
                .unwrap_or_default();
            items.push(FeedItem {
                title,
                url,
                published,
                summary,
            });
        }
        if !items.is_empty() {
            break;
        }
    }
    items
}

fn find_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    haystack
        .to_ascii_lowercase()
        .find(&needle.to_ascii_lowercase())
}

fn unwrap_cdata(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("<![CDATA[") {
        rest.strip_suffix("]]>").unwrap_or(rest).to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn extract_xml_tag(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = find_case_insensitive(block, &open)?;
    let rest = &block[start + open.len()..];
    let first = rest.as_bytes().first().copied()?;
    if first != b'>' && !first.is_ascii_whitespace() {
        return None;
    }
    let gt = rest.find('>')?;
    if gt > 0 && rest.as_bytes()[gt - 1] == b'/' {
        return None;
    }
    let inner = &rest[gt + 1..];
    let close = format!("</{tag}>");
    let end = find_case_insensitive(inner, &close)?;
    Some(inner[..end].to_owned())
}

fn extract_atom_href(block: &str) -> Option<String> {
    let start = find_case_insensitive(block, "<link")?;
    let rest = &block[start..];
    let end = rest.find('>')?;
    let tag = &rest[..end];
    let href_pos = find_case_insensitive(tag, "href=")?;
    let after = tag[href_pos + 5..].trim_start();
    let quote = after.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let value = &after[1..];
    let close = value.find(quote)?;
    let url = decode_xml_entities(value[..close].trim());
    (url.starts_with("http://") || url.starts_with("https://")).then_some(url)
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}
