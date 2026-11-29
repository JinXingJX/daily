use super::*;
use crate::runtime::DailyRuntime;
use serde_json::json;
use std::fs;

async fn rpc(runtime: &DailyRuntime, plugin_id: &str, method: &str, payload: Value) -> Value {
    runtime
        .invoke(
            "plugin_host_rpc",
            json!({ "input": { "pluginId": plugin_id, "method": method, "payload": payload } }),
        )
        .await
        .unwrap_or_else(|error| panic!("RPC {plugin_id}/{method} failed: {error}"))
}

fn ensure_running_turn(runtime: &DailyRuntime) -> u64 {
    let mut state = runtime.store().state.lock().unwrap();
    if let Some(turn_id) = state
        .session(1)
        .and_then(|session| session.turns.last())
        .map(|turn| turn.id)
    {
        return turn_id;
    }
    state
        .queue_turn(1, "Native workbench test", vec![])
        .unwrap()
}

async fn run_capability_tool(
    runtime: &DailyRuntime,
    plugin_id: &str,
    tool_id: &str,
    args: Value,
) -> Value {
    // Ensure background native runner & capability readiness are started.
    crate::plugins::native::start_runner(&runtime.handle);
    let turn_id = ensure_running_turn(runtime);
    let specs =
        crate::capabilities::list_plugin_tools(runtime.store(), &[plugin_id.to_owned()], None);
    let spec = specs
        .into_iter()
        .find(|spec| spec.tool.id == tool_id)
        .unwrap_or_else(|| panic!("Missing tool spec {plugin_id}/{tool_id}"));
    let (closed_tx, _closed_rx) = tokio::sync::watch::channel(false);
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let scope = crate::mcp::McpTurnScope::new(
        1,
        turn_id,
        vec![plugin_id.to_owned()],
        None,
        runtime.project_root().to_path_buf(),
        false,
        closed_tx,
    );
    let dispatch = crate::capabilities::invoke_for_mcp(&runtime.handle, &spec, args, &scope)
        .unwrap_or_else(|err| panic!("invoke_for_mcp {plugin_id}/{tool_id} failed: {err}"));
    let call_id = match dispatch {
        crate::capabilities::CapabilityDispatch::AwaitCall { call_id } => call_id,
        crate::capabilities::CapabilityDispatch::WorkflowQueued { task_id } => {
            let task_id = task_id.expect("workflow task_id");
            for _ in 0..80 {
                let task = rpc(
                    runtime,
                    plugin_id,
                    "tasks.get",
                    json!({ "taskId": task_id }),
                )
                .await;
                match task["status"].as_str() {
                    Some("completed") => return task["result"].clone(),
                    Some("failed") => panic!("Workflow failed: {}", task["error"]),
                    _ => tokio::time::sleep(Duration::from_millis(25)).await,
                }
            }
            panic!("Timed out waiting for workflow {plugin_id}/{tool_id}");
        }
    };
    tokio::time::timeout(
        Duration::from_secs(5),
        crate::capabilities::await_mcp_call_result(&runtime.handle, 1, &call_id, &scope, cancel_rx),
    )
    .await
    .unwrap_or_else(|_| panic!("Timed out waiting for {plugin_id}/{tool_id}"))
    .unwrap_or_else(|err| panic!("Capability tool {plugin_id}/{tool_id} failed: {err}"))
}

#[test]
fn embedded_manifests_and_skills_validate_and_project() {
    let runtime = DailyRuntime::test_runtime();
    let expected = [
        (WRITER_ID, 9, 3, "manuscript-workflow"),
        (TIMELINE_ID, 5, 2, "market-evidence"),
        (JOURNAL_ID, 5, 4, "journal-editor"),
        (SHORT_DRAMA_ID, 8, 3, "short-drama-production"),
    ];

    for (plugin_id, tool_count, prompt_count, skill_id) in expected {
        let contributes = manifest_contributions(plugin_id).expect("manifest exists");
        crate::capabilities::validate_manifest(&contributes)
            .unwrap_or_else(|err| panic!("{plugin_id} manifest invalid: {err}"));
        assert_eq!(contributes.tools().len(), tool_count);
        assert_eq!(contributes.prompts().len(), prompt_count);
        assert_eq!(contributes.skills().len(), 1);
        assert_eq!(contributes.skills()[0].id, skill_id);

        let skill_body = crate::skills::get(
            runtime.store(),
            &[plugin_id.to_owned()],
            &format!("{plugin_id}/skill/{skill_id}"),
        )
        .expect("builtin skill readable via skills::get");
        assert!(
            skill_body["body"]
                .as_str()
                .is_some_and(|text| text.contains(skill_id)),
            "{plugin_id} skill body should include skill frontmatter"
        );
    }

    let directory = crate::workers::directory(runtime.store()).unwrap();
    for (plugin_id, _, _, _) in expected {
        assert!(
            directory.get(plugin_id).is_some(),
            "Worker directory should expose built-in workbench {plugin_id}"
        );
    }

    let bundle = crate::skills::sync_projected_skills(runtime.store(), None).unwrap();
    assert!(bundle
        .skills
        .iter()
        .any(|s| s.source == format!("plugin-skill:{WRITER_ID}/manuscript-workflow")));
    assert!(bundle
        .skills
        .iter()
        .any(|s| s.source == format!("plugin-skill:{JOURNAL_ID}/journal-editor")));
    assert!(bundle
        .skills
        .iter()
        .any(|s| s.source == format!("plugin-skill:{TIMELINE_ID}/market-evidence")));
    assert!(bundle
        .skills
        .iter()
        .any(|s| s.source == format!("plugin-skill:{SHORT_DRAMA_ID}/short-drama-production")));

    let _ = fs::remove_dir_all(runtime.project_root());
}

#[tokio::test]
async fn journal_native_tools_create_read_append_and_validate_insights() {
    let runtime = DailyRuntime::test_runtime();

    let created = run_capability_tool(
        &runtime,
        JOURNAL_ID,
        "create_entry",
        json!({
            "title": "架构收敛日",
            "date": "2026-11-29",
            "body": "今天完成了原生插件能力接入。明天需要复查回归测试清单。"
        }),
    )
    .await;
    let entry_id = created["entryId"].as_str().unwrap().to_owned();
    assert_eq!(created["artifact"]["viewId"], "journal.main");

    let found = run_capability_tool(
        &runtime,
        JOURNAL_ID,
        "search_entries",
        json!({ "query": "架构收敛" }),
    )
    .await;
    assert_eq!(found["items"].as_array().unwrap().len(), 1);
    assert_eq!(found["items"][0]["id"], entry_id);

    let read = run_capability_tool(
        &runtime,
        JOURNAL_ID,
        "read_entry",
        json!({ "target": { "pluginId": JOURNAL_ID, "kind": "entry", "id": entry_id } }),
    )
    .await;
    let rev = read["revision"].as_u64().unwrap();

    run_capability_tool(
        &runtime,
        JOURNAL_ID,
        "append_entry",
        json!({
            "target": { "pluginId": JOURNAL_ID, "kind": "entry", "id": entry_id },
            "revision": rev,
            "body": "晚上补充：所有单元测试全部通过。"
        }),
    )
    .await;

    let updated = run_capability_tool(
        &runtime,
        JOURNAL_ID,
        "read_entry",
        json!({ "target": { "pluginId": JOURNAL_ID, "kind": "entry", "id": entry_id } }),
    )
    .await;
    assert!(updated["body"]
        .as_str()
        .unwrap()
        .contains("晚上补充：所有单元测试全部通过。"));
    let next_rev = updated["revision"].as_u64().unwrap();

    let saved_insight = run_capability_tool(
        &runtime,
        JOURNAL_ID,
        "save_insight",
        json!({
            "target": { "pluginId": JOURNAL_ID, "kind": "entry", "id": entry_id },
            "revision": next_rev,
            "mode": "todos",
            "insight": {
                "todos": [{
                    "title": "复查回归测试清单",
                    "kind": "verify",
                    "due": "2026-11-30",
                    "evidence": "明天需要复查回归测试清单。"
                }]
            }
        }),
    )
    .await;
    assert_eq!(saved_insight["entryId"], entry_id);

    runtime.shutdown();
    let _ = fs::remove_dir_all(runtime.project_root());
}

#[tokio::test]
async fn writer_native_tools_read_search_and_create_proposals() {
    let runtime = DailyRuntime::test_runtime();
    let project_id = "writer-demo";
    let chapter_id = "chapter-1";
    let chapter_body = "夜雨落在青石巷口，林渊推开木门。";
    let hash = writer::content_hash(chapter_body);

    rpc(
        &runtime,
        WRITER_ID,
        "plugin.files.writeText",
        json!({
            "path": format!("projects/{project_id}/project.json"),
            "content": json!({
                "schemaVersion": 3,
                "id": project_id,
                "title": "青石夜雨",
                "outline": "古风悬疑长篇",
                "volumes": [{ "id": "vol-1", "title": "第一卷", "rank": 1024.0, "summary": "" }],
                "chapters": [{
                    "id": chapter_id,
                    "volumeId": "vol-1",
                    "title": "第一章 雨夜",
                    "summary": "林渊登场",
                    "status": "draft",
                    "rank": 1024.0,
                    "contentHash": hash,
                }],
                "updatedAt": 1000
            }).to_string()
        }),
    )
    .await;
    rpc(
        &runtime,
        WRITER_ID,
        "plugin.files.writeText",
        json!({
            "path": format!("projects/{project_id}/chapters/{chapter_id}.md"),
            "content": chapter_body,
        }),
    )
    .await;

    let projects = run_capability_tool(
        &runtime,
        WRITER_ID,
        "search_projects",
        json!({ "query": "青石" }),
    )
    .await;
    assert_eq!(projects.as_array().unwrap().len(), 1);

    let read = run_capability_tool(
        &runtime,
        WRITER_ID,
        "read_chapter",
        json!({ "target": { "pluginId": WRITER_ID, "kind": "chapter", "id": format!("{project_id}/{chapter_id}") } }),
    )
    .await;
    assert_eq!(read["revision"], hash);
    assert_eq!(read["text"], chapter_body);

    let searched = run_capability_tool(
        &runtime,
        WRITER_ID,
        "search_book",
        json!({
            "target": { "pluginId": WRITER_ID, "kind": "project", "id": project_id },
            "query": "林渊"
        }),
    )
    .await;
    assert_eq!(searched["matches"].as_array().unwrap().len(), 1);

    let proposal = run_capability_tool(
        &runtime,
        WRITER_ID,
        "create_proposal",
        json!({
            "target": { "pluginId": WRITER_ID, "kind": "chapter", "id": format!("{project_id}/{chapter_id}") },
            "revision": hash,
            "title": "强化氛围描写",
            "summary": "补充雨声与灯影细节",
            "text": "夜雨急急落在青石巷口，灯影摇曳，林渊推开吱呀作响的木门。"
        }),
    )
    .await;
    assert_eq!(proposal["artifact"]["viewId"], "writer.workbench");

    let raw_proposals = rpc(
        &runtime,
        WRITER_ID,
        "plugin.files.readText",
        json!({ "path": format!("projects/{project_id}/proposals.json") }),
    )
    .await;
    let parsed: Value = serde_json::from_str(raw_proposals["content"].as_str().unwrap()).unwrap();
    assert_eq!(parsed["proposals"].as_array().unwrap().len(), 1);

    runtime.shutdown();
    let _ = fs::remove_dir_all(runtime.project_root());
}

#[tokio::test]
async fn timeline_and_short_drama_native_tools_roundtrip() {
    let runtime = DailyRuntime::test_runtime();

    // Timeline seed + search/read/save_analysis
    rpc(
        &runtime,
        TIMELINE_ID,
        "storage.set",
        json!({
            "key": "timeline.state.v1",
            "value": {
                "version": 3,
                "events": [{
                    "id": "evt-fomc",
                    "title": "FOMC 利率决议",
                    "scheduledAt": "2026-12-10T03:00:00+08:00",
                    "category": "macro",
                    "impact": "high",
                    "status": "upcoming",
                    "symbols": ["USD", "GOLD"],
                    "thesis": "关注点阵图变化",
                    "sourceUrls": ["https://example.com/fomc"],
                    "updatedAt": 42,
                    "lease": null
                }],
                "runs": [],
                "updatedAt": 42
            }
        }),
    )
    .await;

    let found = run_capability_tool(
        &runtime,
        TIMELINE_ID,
        "search_events",
        json!({ "query": "FOMC" }),
    )
    .await;
    assert_eq!(found["items"][0]["id"], "evt-fomc");

    let saved = run_capability_tool(
        &runtime,
        TIMELINE_ID,
        "save_analysis",
        json!({
            "target": { "pluginId": TIMELINE_ID, "kind": "event", "id": "evt-fomc" },
            "revision": 42,
            "summary": "维持利率不变，措辞偏鹰。",
            "marketReaction": "美债收益率上行，黄金承压。",
            "verdict": "bearish",
            "confidence": 75,
            "evidence": [{ "title": "FOMC 声明", "url": "https://example.com/fomc" }]
        }),
    )
    .await;
    assert_eq!(saved["artifact"]["viewId"], "timeline.dashboard");

    // Short Drama seed + search/list/read/create_proposal
    let film_id = "film-demo";
    let rev_path = format!("projects/{film_id}/revisions/1-init.json");
    rpc(
        &runtime,
        SHORT_DRAMA_ID,
        "plugin.files.writeText",
        json!({
            "path": rev_path,
            "content": json!({
                "schemaVersion": 1,
                "id": film_id,
                "title": "雨夜出租车",
                "revision": 1,
                "format": "shortfilm",
                "aspect": "16:9",
                "style": "写实夜景",
                "brief": "两位陌生人在雨夜同乘。",
                "episodes": [{
                    "id": "ep-1",
                    "title": "第 1 集",
                    "scenes": [{
                        "id": "scene-1",
                        "title": "雨夜车厢",
                        "script": "雨刷左右摆动。",
                        "staging": "",
                        "light": "",
                        "shots": []
                    }]
                }],
                "assets": [],
                "segments": [],
                "takes": [],
                "proposals": [],
                "issues": [],
                "subtitles": [],
                "selections": {}
            }).to_string()
        }),
    )
    .await;
    rpc(
        &runtime,
        SHORT_DRAMA_ID,
        "storage.set",
        json!({
            "key": format!("studio.project.{film_id}"),
            "value": {
                "id": film_id,
                "title": "雨夜出租车",
                "revision": 1,
                "updatedAt": 100,
                "path": rev_path,
            }
        }),
    )
    .await;

    let films = run_capability_tool(
        &runtime,
        SHORT_DRAMA_ID,
        "search_projects",
        json!({ "query": "雨夜" }),
    )
    .await;
    assert_eq!(films.as_array().unwrap().len(), 1);

    let prop = run_capability_tool(
        &runtime,
        SHORT_DRAMA_ID,
        "create_proposal",
        json!({
            "target": { "pluginId": SHORT_DRAMA_ID, "kind": "scene", "id": format!("{film_id}/scene-1") },
            "revision": 1,
            "kind": "script",
            "script": "雨刷左右摆动，后视镜里闪过车灯。",
            "notes": "增加视觉悬念"
        }),
    )
    .await;
    assert_eq!(prop["artifact"]["viewId"], "shortdrama.workbench");

    runtime.shutdown();
    let _ = fs::remove_dir_all(runtime.project_root());
}

#[test]
fn pure_helpers_parse_dates_json_html_and_feeds() {
    assert_eq!(ymd_from_unix_secs(0), "1970-01-01");
    assert!(is_valid_ymd("2024-02-29"));
    assert!(!is_valid_ymd("2025-02-29"));
    assert!(!is_valid_ymd("2026-13-01"));

    let parsed = parse_model_json("```json\n{\"ok\": true}\n```").unwrap();
    assert_eq!(parsed["ok"], true);

    let text = strip_html_to_text("<script>bad()</script><p>Hello &amp; world</p>");
    assert_eq!(text, "Hello & world");

    let rss = r#"<rss><channel><item><title><![CDATA[Fed holds rates]]></title><link>https://example.com/fed</link><pubDate>Mon, 01 Jan 2026</pubDate><description>Details &amp; notes</description></item></channel></rss>"#;
    let items = parse_feed_items(rss, 5);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "Fed holds rates");
    assert_eq!(items[0].url, "https://example.com/fed");

    let atom = r#"<feed><entry><title>Atom News</title><link href="https://example.com/atom"/><updated>2026-01-01</updated><summary>Brief</summary></entry></feed>"#;
    let atom_items = parse_feed_items(atom, 5);
    assert_eq!(atom_items.len(), 1);
    assert_eq!(atom_items[0].url, "https://example.com/atom");
}
