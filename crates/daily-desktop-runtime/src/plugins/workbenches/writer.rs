//! Native Rust capability tools and AI pipelines for `daily.writer`.

use super::{
    completed, now_secs, parse_model_json, req_str, target_id, truncate_chars, valid_component,
    WorkbenchContext,
};
use serde_json::{json, Value};

const LEASE_KEY: &str = "writer.mutation.lock.v1";
const BUSY_MSG: &str = "另一个 Writer 操作正在保存，请稍后重试。";
const RANK_STEP: f64 = 1024.0;
const PROPOSAL_LIMIT: usize = 80;

fn base36(mut value: u64) -> String {
    if value == 0 {
        return "0".into();
    }
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut chars = Vec::new();
    while value > 0 {
        chars.push(DIGITS[(value % 36) as usize] as char);
        value /= 36;
    }
    chars.into_iter().rev().collect()
}

/// Strips standalone `![caption](image:id)` lines before hashing, matching GPUI `writer.rs`
/// and `daily-writer-plugin`'s `stripImageMarkup` + `contentHash`.
pub(crate) fn content_hash(body: &str) -> String {
    let mut cleaned = String::with_capacity(body.len());
    for chunk in body.split_inclusive('\n') {
        let line = chunk.trim();
        let is_image_line =
            line.starts_with("![") && line.ends_with(')') && line.contains("](image:");
        if !is_image_line {
            cleaned.push_str(chunk);
        }
    }
    let (mut h1, mut h2) = (0xdeadbeef_u32, 0x41c6ce57_u32);
    let mut utf16_len = 0_u64;
    for code in cleaned.encode_utf16() {
        utf16_len += 1;
        h1 = (h1 ^ u32::from(code)).wrapping_mul(2_654_435_761);
        h2 = (h2 ^ u32::from(code)).wrapping_mul(1_597_334_677);
    }
    h1 = (h1 ^ (h1 >> 16)).wrapping_mul(2_246_822_507)
        ^ (h2 ^ (h2 >> 13)).wrapping_mul(3_266_489_909);
    h2 = (h2 ^ (h2 >> 16)).wrapping_mul(2_246_822_507)
        ^ (h1 ^ (h1 >> 13)).wrapping_mul(3_266_489_909);
    let hash = (u64::from(h2 & 2_097_151) << 32) | u64::from(h1);
    format!("{}{}", base36(hash), base36(utf16_len))
}

fn split_chapter_ref(raw: &str) -> Result<(String, String), String> {
    let mut parts = raw.split('/');
    let project_id = parts.next().unwrap_or("");
    let chapter_id = parts.next().unwrap_or("");
    if project_id.is_empty()
        || chapter_id.is_empty()
        || parts.next().is_some()
        || !valid_component(project_id)
        || !valid_component(chapter_id)
    {
        return Err("Select a chapter.".into());
    }
    Ok((project_id.to_owned(), chapter_id.to_owned()))
}

async fn load_project(ctx: &WorkbenchContext, project_id: &str) -> Result<Value, String> {
    if !valid_component(project_id) {
        return Err("Invalid Writer project id.".into());
    }
    let project = ctx
        .read_json(&format!("projects/{project_id}/project.json"))
        .await?;
    if project["id"] != project_id || project["schemaVersion"] != 3 {
        return Err("This Writer project is unavailable or outdated.".into());
    }
    Ok(project)
}

async fn list_projects(ctx: &WorkbenchContext) -> Result<Vec<Value>, String> {
    let entries = ctx.list_dir("projects").await.unwrap_or_default();
    let mut projects = Vec::new();
    for entry in entries {
        if entry["isDirectory"] != true {
            continue;
        }
        let Some(id) = entry["name"].as_str() else {
            continue;
        };
        if !valid_component(id) {
            continue;
        }
        if let Ok(project) = load_project(ctx, id).await {
            projects.push(project);
        }
    }
    projects.sort_by_key(|item| std::cmp::Reverse(item["updatedAt"].as_i64().unwrap_or(0)));
    Ok(projects)
}

async fn load_chapter_text(
    ctx: &WorkbenchContext,
    project_id: &str,
    chapter_id: &str,
) -> Result<String, String> {
    if !valid_component(project_id) || !valid_component(chapter_id) {
        return Err("Invalid chapter path.".into());
    }
    Ok(ctx
        .read_optional_text(&format!("projects/{project_id}/chapters/{chapter_id}.md"))
        .await?
        .unwrap_or_default())
}

async fn load_proposals(ctx: &WorkbenchContext, project_id: &str) -> Result<Vec<Value>, String> {
    let Some(raw) = ctx
        .read_optional_text(&format!("projects/{project_id}/proposals.json"))
        .await?
    else {
        return Ok(Vec::new());
    };
    let parsed: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
    Ok(parsed["proposals"].as_array().cloned().unwrap_or_default())
}

async fn append_proposal(
    ctx: &WorkbenchContext,
    project_id: &str,
    proposal: Value,
) -> Result<(), String> {
    let proposal_id = proposal["id"].as_str().unwrap_or("").to_owned();
    ctx.with_storage_lease(LEASE_KEY, 120_000, BUSY_MSG, || async {
        let mut proposals = load_proposals(ctx, project_id).await?;
        if !proposals
            .iter()
            .any(|item| item["id"].as_str() == Some(&proposal_id))
        {
            proposals.push(proposal);
            if proposals.len() > PROPOSAL_LIMIT {
                let drop_count = proposals.len() - PROPOSAL_LIMIT;
                proposals.drain(0..drop_count);
            }
            let body = serde_json::to_string(&json!({ "proposals": proposals }))
                .map_err(|error| error.to_string())?;
            ctx.write_text(&format!("projects/{project_id}/proposals.json"), &body)
                .await?;
        }
        Ok(())
    })
    .await
}

fn ordered_chapters(project: &Value) -> Vec<Value> {
    let mut volume_ranks = std::collections::HashMap::new();
    for volume in project["volumes"].as_array().into_iter().flatten() {
        if let Some(id) = volume["id"].as_str() {
            volume_ranks.insert(id.to_owned(), volume["rank"].as_f64().unwrap_or(0.0));
        }
    }
    let mut chapters = project["chapters"].as_array().cloned().unwrap_or_default();
    chapters.sort_by(|left, right| {
        let lv = volume_ranks
            .get(left["volumeId"].as_str().unwrap_or(""))
            .copied()
            .unwrap_or(0.0);
        let rv = volume_ranks
            .get(right["volumeId"].as_str().unwrap_or(""))
            .copied()
            .unwrap_or(0.0);
        lv.total_cmp(&rv).then_with(|| {
            left["rank"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&right["rank"].as_f64().unwrap_or(0.0))
        })
    });
    chapters
}

fn rank_between(after: Option<f64>, next: Option<f64>) -> f64 {
    match (after, next) {
        (Some(a), Some(b)) if (b - a).abs() > f64::EPSILON => (a + b) / 2.0,
        (Some(a), _) => a + RANK_STEP,
        (None, Some(b)) => b - RANK_STEP,
        (None, None) => RANK_STEP,
    }
}

fn proposal_artifact(project_id: &str, proposal_id: &str, title: &str) -> Value {
    json!({
        "viewId": "writer.workbench",
        "target": { "kind": "proposal", "id": format!("{project_id}/{proposal_id}") },
        "title": title,
    })
}

async fn read_chapter_response(
    ctx: &WorkbenchContext,
    project_id: &str,
    chapter_id: &str,
    offset: usize,
) -> Result<Value, String> {
    let project = load_project(ctx, project_id).await?;
    let chapter = project["chapters"]
        .as_array()
        .and_then(|list| list.iter().find(|item| item["id"] == chapter_id))
        .ok_or("This chapter is unavailable.")?;
    let text = load_chapter_text(ctx, project_id, chapter_id).await?;
    let revision = content_hash(&text);
    let chars: Vec<char> = text.chars().collect();
    let start = offset.min(chars.len());
    let end = (start + 16_000).min(chars.len());
    let slice: String = chars[start..end].iter().collect();
    let next_offset = (end < chars.len()).then_some(end);
    Ok(completed(json!({
        "id": format!("{project_id}/{chapter_id}"),
        "title": chapter["title"],
        "revision": revision,
        "offset": start,
        "text": slice,
        "nextOffset": next_offset,
    })))
}

pub(crate) async fn call_tool(
    ctx: &mut WorkbenchContext,
    tool_id: &str,
    args: &Value,
) -> Result<Value, String> {
    match tool_id {
        "search_projects" => {
            let query = args["query"].as_str().unwrap_or("").to_lowercase();
            let cursor = args["cursor"].as_u64().unwrap_or(0) as usize;
            let items: Vec<Value> = list_projects(ctx)
                .await?
                .into_iter()
                .filter(|item| {
                    query.is_empty()
                        || item["title"]
                            .as_str()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&query)
                })
                .skip(cursor)
                .take(25)
                .map(|item| {
                    json!({
                        "id": item["id"],
                        "title": item["title"],
                        "updatedAt": item["updatedAt"],
                        "chapterCount": item["chapters"].as_array().map_or(0, Vec::len),
                    })
                })
                .collect();
            Ok(completed(Value::Array(items)))
        }
        "list_chapters" => {
            let project_id = target_id(args)?;
            let project = load_project(ctx, project_id).await?;
            let cursor = args["cursor"].as_u64().unwrap_or(0) as usize;
            let ordered = ordered_chapters(&project);
            let chapters: Vec<Value> = ordered
                .iter()
                .skip(cursor)
                .take(40)
                .map(|chapter| {
                    json!({
                        "id": format!("{project_id}/{}", chapter["id"].as_str().unwrap_or("")),
                        "title": chapter["title"],
                        "summary": chapter["summary"],
                        "revision": chapter["contentHash"],
                    })
                })
                .collect();
            let next_cursor = (cursor + 40 < ordered.len()).then_some(cursor + 40);
            Ok(completed(json!({
                "id": project["id"],
                "title": project["title"],
                "outline": truncate_chars(project["outline"].as_str().unwrap_or(""), 5000),
                "chapters": chapters,
                "nextCursor": next_cursor,
            })))
        }
        "read_chapter" => {
            let (project_id, chapter_id) = split_chapter_ref(target_id(args)?)?;
            let offset = args["offset"].as_u64().unwrap_or(0) as usize;
            read_chapter_response(ctx, &project_id, &chapter_id, offset).await
        }
        "read_project_chapter" => {
            let project_id = target_id(args)?;
            let reference = req_str(args, "chapter")?;
            let prefix = format!("{project_id}/");
            let chapter_id = reference
                .strip_prefix(&prefix)
                .filter(|id| valid_component(id))
                .ok_or("Choose a chapter from this project.")?;
            let offset = args["offset"].as_u64().unwrap_or(0) as usize;
            read_chapter_response(ctx, project_id, chapter_id, offset).await
        }
        "search_book" => {
            let project_id = target_id(args)?;
            let query = req_str(args, "query")?.to_lowercase();
            let cursor = args["cursor"].as_u64().unwrap_or(0) as usize;
            let project = load_project(ctx, project_id).await?;
            let ordered = ordered_chapters(&project);
            let mut matches = Vec::new();
            for chapter in ordered.iter().skip(cursor).take(24) {
                let Some(chapter_id) = chapter["id"].as_str() else {
                    continue;
                };
                let text = load_chapter_text(ctx, project_id, chapter_id).await?;
                let lower = text.to_lowercase();
                if let Some(byte_idx) = lower.find(&query) {
                    let char_offset = lower[..byte_idx].chars().count();
                    let chars: Vec<char> = text.chars().collect();
                    let start = char_offset.saturating_sub(150);
                    let end = (char_offset + 350).min(chars.len());
                    let excerpt: String = chars[start..end].iter().collect();
                    matches.push(json!({
                        "id": format!("{project_id}/{chapter_id}"),
                        "title": chapter["title"],
                        "excerpt": excerpt,
                        "offset": char_offset,
                    }));
                }
            }
            let next_cursor = (cursor + 24 < ordered.len()).then_some(cursor + 24);
            Ok(completed(json!({
                "matches": matches,
                "nextCursor": next_cursor,
            })))
        }
        "create_proposal" => {
            let (project_id, chapter_id) = split_chapter_ref(target_id(args)?)?;
            let proposal_id = format!("proposal-{}", ctx.task_id);
            if let Some(existing) = load_proposals(ctx, &project_id)
                .await?
                .into_iter()
                .find(|item| item["id"] == proposal_id)
            {
                let title = existing["title"].as_str().unwrap_or("修订提案");
                return Ok(completed(json!({
                    "proposalId": proposal_id,
                    "artifact": proposal_artifact(&project_id, &proposal_id, title),
                })));
            }
            let project = load_project(ctx, &project_id).await?;
            let chapter = project["chapters"]
                .as_array()
                .and_then(|list| list.iter().find(|item| item["id"] == chapter_id))
                .ok_or("This chapter is unavailable.")?;
            let before = load_chapter_text(ctx, &project_id, &chapter_id).await?;
            let revision = content_hash(&before);
            if args["revision"].as_str() != Some(revision.as_str()) {
                return Err(format!(
                    "The chapter changed. Current revision is {revision}."
                ));
            }
            let after = req_str(args, "text")?;
            let title = req_str(args, "title")?;
            let summary = req_str(args, "summary")?;
            let proposal = json!({
                "id": proposal_id,
                "title": title,
                "summary": summary,
                "instruction": summary,
                "previewMarkdown": summary,
                "risks": [],
                "changes": [{
                    "id": format!("{proposal_id}-text"),
                    "kind": "text",
                    "doc": { "kind": "chapter", "id": chapter_id },
                    "title": chapter["title"],
                    "summary": summary,
                    "before": before,
                    "after": after,
                }],
                "status": "pending",
                "createdAt": now_secs(),
                "appliedAt": Value::Null,
                "appliedChangeIds": [],
                "undo": Value::Null,
                "conversationId": Value::Null,
                "source": Value::Null,
            });
            append_proposal(ctx, &project_id, proposal).await?;
            Ok(completed(json!({
                "proposalId": proposal_id,
                "artifact": proposal_artifact(&project_id, &proposal_id, title),
            })))
        }
        "create_chapter_proposal" => {
            let project_id = target_id(args)?;
            let proposal_id = format!("proposal-{}", ctx.task_id);
            if let Some(existing) = load_proposals(ctx, project_id)
                .await?
                .into_iter()
                .find(|item| item["id"] == proposal_id)
            {
                let title = existing["title"].as_str().unwrap_or("新章提案");
                return Ok(completed(json!({
                    "proposalId": proposal_id,
                    "artifact": proposal_artifact(project_id, &proposal_id, title),
                })));
            }
            let project = load_project(ctx, project_id).await?;
            let chapters = ordered_chapters(&project);
            let after_chapter = if let Some(after_ref) = args["afterChapterId"].as_str() {
                let prefix = format!("{project_id}/");
                let after_id = after_ref
                    .strip_prefix(&prefix)
                    .ok_or("Choose a chapter from this project.")?;
                let found = chapters
                    .iter()
                    .find(|ch| ch["id"] == after_id)
                    .ok_or("Choose a chapter from this project.")?;
                Some(found.clone())
            } else {
                chapters.last().cloned()
            };
            let volume_id = after_chapter
                .as_ref()
                .and_then(|ch| ch["volumeId"].as_str())
                .or_else(|| project["volumes"][0]["id"].as_str())
                .ok_or("Create a volume before proposing a chapter.")?
                .to_owned();
            let same_volume: Vec<&Value> = chapters
                .iter()
                .filter(|ch| ch["volumeId"].as_str() == Some(&volume_id))
                .collect();
            let next_rank = match &after_chapter {
                Some(after) => {
                    let pos = same_volume.iter().position(|ch| ch["id"] == after["id"]);
                    let next = pos.and_then(|idx| same_volume.get(idx + 1));
                    rank_between(
                        after["rank"].as_f64(),
                        next.and_then(|ch| ch["rank"].as_f64()),
                    )
                }
                None => rank_between(None, same_volume.first().and_then(|ch| ch["rank"].as_f64())),
            };
            let title = req_str(args, "title")?;
            let summary = req_str(args, "summary")?;
            let text = req_str(args, "text")?;
            if title.chars().count() > 200
                || summary.chars().count() > 2500
                || text.chars().count() > 48_000
            {
                return Err("The chapter title, summary or draft is too long.".into());
            }
            let chapter_id = format!("chapter-{}", ctx.task_id);
            let now = now_secs();
            let create_chapter = json!({
                "id": chapter_id,
                "volumeId": volume_id,
                "title": title,
                "summary": summary,
                "status": "draft",
                "rank": next_rank,
                "povCharacterId": Value::Null,
                "storyNodeIds": [],
                "wordCount": text.chars().filter(|c| !c.is_whitespace()).count(),
                "contentHash": content_hash(text),
                "targetWords": 0,
                "notes": "",
                "updatedAt": now,
            });
            let proposal = json!({
                "id": proposal_id,
                "title": title,
                "summary": summary,
                "instruction": summary,
                "previewMarkdown": summary,
                "risks": [],
                "changes": [{
                    "id": format!("{proposal_id}-text"),
                    "kind": "text",
                    "doc": { "kind": "chapter", "id": chapter_id },
                    "title": title,
                    "summary": summary,
                    "before": "",
                    "after": text,
                    "createChapter": create_chapter,
                }],
                "status": "pending",
                "createdAt": now,
                "appliedAt": Value::Null,
                "appliedChangeIds": [],
                "undo": Value::Null,
                "conversationId": Value::Null,
                "source": Value::Null,
            });
            append_proposal(ctx, project_id, proposal).await?;
            Ok(completed(json!({
                "proposalId": proposal_id,
                "artifact": proposal_artifact(project_id, &proposal_id, title),
            })))
        }
        "batch_rewrite" => {
            let project_id = target_id(args)?;
            let proposal_id = format!("proposal-{}", ctx.task_id);
            if let Some(existing) = load_proposals(ctx, project_id)
                .await?
                .into_iter()
                .find(|item| item["id"] == proposal_id)
            {
                let title = existing["title"].as_str().unwrap_or("批量修订");
                let changes = existing["changes"].as_array().map_or(0, Vec::len);
                return Ok(completed(json!({
                    "proposalId": proposal_id,
                    "changes": changes,
                    "artifact": proposal_artifact(project_id, &proposal_id, title),
                })));
            }
            let project = load_project(ctx, project_id).await?;
            let instruction = req_str(args, "instruction")?;
            if instruction.chars().count() > 6000 {
                return Err("The batch revision instruction is too long.".into());
            }
            let raw_ids = args["chapterIds"]
                .as_array()
                .ok_or("Missing tool argument chapterIds.")?;
            let mut chapter_ids = Vec::new();
            for raw in raw_ids {
                let Some(id) = raw.as_str() else {
                    continue;
                };
                if !chapter_ids.iter().any(|existing| existing == id) {
                    chapter_ids.push(id.to_owned());
                }
            }
            if chapter_ids.is_empty() || chapter_ids.len() > 60 {
                return Err("Choose 1–60 chapters from this project.".into());
            }
            let chapters_meta = project["chapters"].as_array().cloned().unwrap_or_default();
            for id in &chapter_ids {
                if !chapters_meta.iter().any(|ch| ch["id"].as_str() == Some(id)) {
                    return Err("Choose 1–60 chapters from this project.".into());
                }
            }

            let mut changes = Vec::new();
            let total = chapter_ids.len();
            let outline = truncate_chars(project["outline"].as_str().unwrap_or(""), 3000);
            for (index, chapter_id) in chapter_ids.iter().enumerate() {
                let chapter = chapters_meta
                    .iter()
                    .find(|ch| ch["id"].as_str() == Some(chapter_id))
                    .ok_or("Chapter not found.")?;
                let ch_title = chapter["title"].as_str().unwrap_or(chapter_id);
                ctx.update_progress(json!({
                    "message": format!("{}/{} {ch_title}", index + 1, total)
                }))
                .await?;
                let before = load_chapter_text(ctx, project_id, chapter_id).await?;
                let response = ctx
                    .journaled_call(
                        &format!("batch-rewrite-{chapter_id}"),
                        "model.invoke",
                        json!({
                            "system": "你是长篇小说修订编辑。严格遵循作者的修改要求，保持原有叙述视角、人物关系和既有剧情事实一致。直接输出修订后的完整章节正文，不要加代码块或多余解释。",
                            "prompt": format!(
                                "作品：《{}》\n全书大纲：{outline}\n章节：{ch_title}\n修改要求：{instruction}\n\n原文：\n{}",
                                project["title"].as_str().unwrap_or(""),
                                truncate_chars(&before, 32_000),
                            ),
                            "maxOutputTokens": 8000,
                            "temperature": 0.5,
                        }),
                    )
                    .await?;
                let after = response["text"].as_str().unwrap_or("").trim().to_owned();
                if after.is_empty() || after == before.trim() {
                    continue;
                }
                changes.push(json!({
                    "id": format!("{proposal_id}-{chapter_id}"),
                    "kind": "text",
                    "doc": { "kind": "chapter", "id": chapter_id },
                    "title": ch_title,
                    "summary": truncate_chars(instruction, 200),
                    "before": before,
                    "after": after,
                }));
            }
            let title = format!("批量改写（{} 章）", changes.len());
            let proposal = json!({
                "id": proposal_id,
                "title": title,
                "summary": truncate_chars(instruction, 500),
                "instruction": instruction,
                "previewMarkdown": truncate_chars(instruction, 500),
                "risks": [],
                "changes": changes,
                "status": "pending",
                "createdAt": now_secs(),
                "appliedAt": Value::Null,
                "appliedChangeIds": [],
                "undo": Value::Null,
                "conversationId": Value::Null,
                "source": Value::Null,
            });
            let count = proposal["changes"].as_array().map_or(0, Vec::len);
            append_proposal(ctx, project_id, proposal).await?;
            Ok(completed(json!({
                "proposalId": proposal_id,
                "changes": count,
                "artifact": proposal_artifact(project_id, &proposal_id, &title),
            })))
        }
        "generate_atlas_draft" => {
            let project_id = target_id(args)?;
            let artifact = json!({
                "viewId": "writer.workbench",
                "target": { "kind": "atlas", "id": project_id },
                "title": "世界地图草稿",
            });
            if let Some(summary) = ctx.checkpoint["summary"].as_str() {
                return Ok(completed(json!({
                    "summary": summary,
                    "warnings": ctx.checkpoint["warnings"],
                    "mapId": ctx.checkpoint["mapId"],
                    "artifact": artifact,
                })));
            }
            let project = load_project(ctx, project_id).await?;
            let mode = req_str(args, "mode")?;
            let instruction = args["instruction"].as_str().unwrap_or("");
            let existing_draft = ctx
                .read_optional_text(&format!("projects/{project_id}/atlas/draft.json"))
                .await?
                .or(ctx
                    .read_optional_text(&format!("projects/{project_id}/atlas/atlas.json"))
                    .await?);
            ctx.update_progress(json!({ "message": format!("正在生成世界地图草稿 ({mode})…") }))
                .await?;

            let response = ctx
                .journaled_call(
                    &format!("atlas-draft-{mode}"),
                    "model.invoke",
                    json!({
                        "system": "你是小说世界观与地理设定设计师。根据作品大纲、现有地图与作者指令，输出严格 JSON 格式的世界地图草稿：{\"summary\":\"本次改动摘要\",\"mapId\":\"root\",\"title\":\"地图名\",\"regions\":[{\"id\":\"r1\",\"name\":\"地区名\",\"summary\":\"说明\"}],\"places\":[{\"id\":\"p1\",\"name\":\"地点名\",\"regionId\":\"r1\",\"kind\":\"city\",\"summary\":\"说明\"}],\"routes\":[{\"from\":\"p1\",\"to\":\"p2\",\"label\":\"路线\"}],\"warnings\":[]}。仅输出 JSON。",
                        "prompt": format!(
                            "模式：{mode}\n作品：《{}》\n大纲：{}\n指令：{instruction}\n现有地图：{}",
                            project["title"].as_str().unwrap_or(""),
                            truncate_chars(project["outline"].as_str().unwrap_or(""), 4000),
                            truncate_chars(existing_draft.as_deref().unwrap_or("{}"), 8000),
                        ),
                        "maxOutputTokens": 4500,
                        "temperature": 0.4,
                    }),
                )
                .await?;
            let parsed = parse_model_json(response["text"].as_str().unwrap_or(""))?;
            let map_id = args["mapId"]
                .as_str()
                .or_else(|| parsed["mapId"].as_str())
                .unwrap_or("root")
                .to_owned();
            let summary = parsed["summary"]
                .as_str()
                .unwrap_or("已生成世界地图草稿")
                .to_owned();
            let warnings = parsed["warnings"].as_array().cloned().unwrap_or_default();
            let mut draft_doc = parsed.clone();
            draft_doc["updatedAt"] = json!(super::now_ms());
            ctx.with_storage_lease(LEASE_KEY, 120_000, BUSY_MSG, || async {
                let raw = serde_json::to_string(&draft_doc).map_err(|e| e.to_string())?;
                ctx.write_text(&format!("projects/{project_id}/atlas/draft.json"), &raw)
                    .await
            })
            .await?;
            ctx.update_checkpoint(json!({
                "summary": summary,
                "warnings": warnings,
                "mapId": map_id,
            }))
            .await?;
            Ok(completed(json!({
                "summary": summary,
                "warnings": warnings,
                "mapId": map_id,
                "artifact": artifact,
            })))
        }
        _ => Err(format!("Unknown writer tool '{tool_id}'.")),
    }
}

pub(crate) async fn run_task(
    ctx: &mut WorkbenchContext,
    kind: &str,
    input: &Value,
) -> Result<Value, String> {
    match kind {
        "writer.assistant" => {
            let project_id = req_str(input, "projectId")?;
            let chapter_id = req_str(input, "chapterId")?;
            let action = input["action"].as_str().unwrap_or("polish");
            let instruction = input["instruction"].as_str().unwrap_or("");
            let project = load_project(ctx, project_id).await?;
            let chapter = project["chapters"]
                .as_array()
                .and_then(|list| list.iter().find(|ch| ch["id"] == chapter_id))
                .ok_or("章节不存在。")?;
            let ch_title = chapter["title"].as_str().unwrap_or(chapter_id);
            let before = load_chapter_text(ctx, project_id, chapter_id).await?;
            let prompt_goal = match action {
                "continue" => "沿着当前章节结尾自然续写 600–1200 字，保持叙述视角、人物语气与节奏一致。输出包含原文与续写部分的完整章节正文。",
                _ => "润色并改进当前章节正文，保留所有核心剧情事实与人物设定，提升画面感、节奏与对话张力。输出完整修订后的章节正文。",
            };
            ctx.update_progress(json!({ "message": format!("AI 正在处理《{ch_title}》…") }))
                .await?;
            let response = ctx
                .journaled_call(
                    &format!("writer-assistant-{action}"),
                    "model.invoke",
                    json!({
                        "system": "你是专业长篇小说编辑与共创作者。直接返回修订/续写后的完整章节正文，不要输出解释或 Markdown 代码块。",
                        "prompt": format!(
                            "作品：《{}》\n全书大纲：{}\n当前章节：{ch_title}\n任务：{prompt_goal}\n额外要求：{instruction}\n\n当前正文：\n{}",
                            project["title"].as_str().unwrap_or(""),
                            truncate_chars(project["outline"].as_str().unwrap_or(""), 3000),
                            truncate_chars(&before, 32_000),
                        ),
                        "maxOutputTokens": 8000,
                        "temperature": 0.6,
                    }),
                )
                .await?;
            let after = response["text"].as_str().unwrap_or("").trim().to_owned();
            if after.is_empty() {
                return Err("模型未返回有效正文建议。".into());
            }
            let proposal_id = format!("proposal-{}", ctx.task_id);
            let label = if action == "continue" {
                format!("AI 续写 · {ch_title}")
            } else {
                format!("AI 润色 · {ch_title}")
            };
            let summary = if instruction.trim().is_empty() {
                label.clone()
            } else {
                truncate_chars(instruction, 240)
            };
            let proposal = json!({
                "id": proposal_id,
                "title": label,
                "summary": summary,
                "instruction": instruction,
                "previewMarkdown": summary,
                "risks": [],
                "changes": [{
                    "id": format!("{proposal_id}-text"),
                    "kind": "text",
                    "doc": { "kind": "chapter", "id": chapter_id },
                    "title": ch_title,
                    "summary": summary,
                    "before": before,
                    "after": after,
                }],
                "status": "pending",
                "createdAt": now_secs(),
                "appliedAt": Value::Null,
                "appliedChangeIds": [],
                "undo": Value::Null,
                "conversationId": Value::Null,
                "source": "gpui",
            });
            append_proposal(ctx, project_id, proposal).await?;
            Ok(completed(json!({
                "proposalId": proposal_id,
                "artifact": proposal_artifact(project_id, &proposal_id, &label),
            })))
        }
        _ => Err(format!("Unknown writer task kind '{kind}'.")),
    }
}
