//! Durable workspace spatial boards (`<workspace>/.daily/boards/<id>.json`).
//!
//! Shared symmetrically by Humans (GPUI Spatial Canvas), Plugins (`board.*` host RPC),
//! and Agents (`board.list`, `board.read`, `board.propose` workspace tools).
//! Enforces strict ID validation, atomic writes, collection bounds, `HumanLocked`
//! immutability, and physics-repelled safe placement for Agent proposals.

use crate::fs_utils::sandbox::resolve_sandboxed_path;
use crate::fs_utils::{atomic_write, read_limited_utf8};
use crate::limits::APP_PRIVATE_DIR_NAME;
use crate::runtime::context::{EventCallback, RuntimeContext};
use crate::util::{random_hex, unix_timestamp};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

static BOARD_IO_LOCK: Mutex<()> = Mutex::new(());

pub(crate) const DEFAULT_BOARD_ID: &str = "main";
const BOARDS_DIR_NAME: &str = "boards";
const MAX_BOARDS: usize = 64;
const MAX_NODES: usize = 256;
const MAX_EDGES: usize = 512;
const MAX_BOARD_BYTES: u64 = 1024 * 1024;
const HUMAN_AVOID_RADIUS: f32 = 220.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardNodeKind {
    AgentCore,
    FileSheet,
    PluginSurface,
    ZoneFrame,
    NoteCard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeSovereignty {
    HumanOwned,
    HumanLocked,
    AgentProvisional,
    CoOwned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardEdgeKind {
    DataPipe,
    AgentTrace,
    EvidenceLink,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardViewport {
    pub x: f32,
    pub y: f32,
    pub zoom: f32,
}

impl Default for BoardViewport {
    fn default() -> Self {
        Self {
            x: 0.,
            y: 0.,
            zoom: 1.,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardNode {
    pub id: String,
    pub kind: BoardNodeKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub sovereignty: NodeSovereignty,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_object_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_agent: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardEdge {
    pub id: String,
    pub from_node: String,
    pub to_node: String,
    pub kind: BoardEdgeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub provisional: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardDocument {
    pub id: String,
    pub title: String,
    pub revision: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub viewport: BoardViewport,
    #[serde(default)]
    pub nodes: Vec<BoardNode>,
    #[serde(default)]
    pub edges: Vec<BoardEdge>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardSummary {
    pub id: String,
    pub title: String,
    pub revision: u64,
    pub updated_at: u64,
    pub node_count: usize,
    pub edge_count: usize,
    pub provisional_count: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GetBoardInput {
    #[serde(default = "default_board_id")]
    pub id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeleteBoardInput {
    pub id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProposeBoardInput {
    #[serde(default = "default_board_id")]
    pub board_id: String,
    #[serde(default)]
    pub author_agent: Option<String>,
    #[serde(default)]
    pub avoid_x: Option<f32>,
    #[serde(default)]
    pub avoid_y: Option<f32>,
    #[serde(default)]
    pub nodes: Vec<ProposedNode>,
    #[serde(default)]
    pub edges: Vec<ProposedEdge>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProposedNode {
    #[serde(default)]
    pub id: Option<String>,
    pub kind: BoardNodeKind,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub x: Option<f32>,
    #[serde(default)]
    pub y: Option<f32>,
    #[serde(default)]
    pub width: Option<f32>,
    #[serde(default)]
    pub height: Option<f32>,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub plugin_id: Option<String>,
    #[serde(default)]
    pub plugin_object_id: Option<String>,
    #[serde(default)]
    pub worktree_branch: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProposedEdge {
    #[serde(default)]
    pub id: Option<String>,
    pub from_node: String,
    pub to_node: String,
    #[serde(default = "default_edge_kind")]
    pub kind: BoardEdgeKind,
    #[serde(default)]
    pub label: Option<String>,
}

fn default_board_id() -> String {
    DEFAULT_BOARD_ID.into()
}

fn default_edge_kind() -> BoardEdgeKind {
    BoardEdgeKind::AgentTrace
}

pub(crate) fn valid_board_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn boards_dir(root: &Path) -> Result<PathBuf, String> {
    resolve_sandboxed_path(root, &format!("{APP_PRIVATE_DIR_NAME}/{BOARDS_DIR_NAME}"))
}

fn board_file(root: &Path, id: &str) -> Result<PathBuf, String> {
    if !valid_board_id(id) {
        return Err(format!("Invalid board id: {id}"));
    }
    resolve_sandboxed_path(
        root,
        &format!("{APP_PRIVATE_DIR_NAME}/{BOARDS_DIR_NAME}/{id}.json"),
    )
}

fn read_board_file(path: &Path) -> Result<BoardDocument, String> {
    let text = read_limited_utf8(path, MAX_BOARD_BYTES as usize, "board file")?;
    let doc: BoardDocument =
        serde_json::from_str(&text).map_err(|e| format!("Malformed board JSON: {e}"))?;
    validate_board(&doc)?;
    Ok(doc)
}

fn validate_board(doc: &BoardDocument) -> Result<(), String> {
    if !valid_board_id(&doc.id) {
        return Err(format!("Invalid board id: {}", doc.id));
    }
    if doc.title.trim().is_empty() || doc.title.len() > 160 {
        return Err("Board title must be 1..160 bytes.".into());
    }
    if !doc.viewport.x.is_finite()
        || !doc.viewport.y.is_finite()
        || !doc.viewport.zoom.is_finite()
        || !(0.2..=3.0).contains(&doc.viewport.zoom)
    {
        return Err("Board viewport contains invalid coordinates or zoom.".into());
    }
    if doc.nodes.len() > MAX_NODES {
        return Err(format!("Board exceeds maximum node limit ({MAX_NODES})."));
    }
    if doc.edges.len() > MAX_EDGES {
        return Err(format!("Board exceeds maximum edge limit ({MAX_EDGES})."));
    }
    for node in &doc.nodes {
        if node.id.is_empty() || node.id.len() > 96 || node.title.len() > 240 {
            return Err("Invalid board node id or title length.".into());
        }
        if !node.x.is_finite()
            || !node.y.is_finite()
            || !node.width.is_finite()
            || !node.height.is_finite()
            || !(80.0..=2400.0).contains(&node.width)
            || !(48.0..=2400.0).contains(&node.height)
        {
            return Err(format!("Invalid geometry on node {}.", node.id));
        }
        if node.body.as_ref().is_some_and(|b| b.len() > 16 * 1024) {
            return Err(format!("Node {} body exceeds 16 KiB.", node.id));
        }
    }
    Ok(())
}

pub(crate) fn default_seeded_board() -> BoardDocument {
    let now = unix_timestamp();
    BoardDocument {
        id: DEFAULT_BOARD_ID.into(),
        title: "主空间画板 · Main Studio".into(),
        revision: 1,
        updated_at: now,
        viewport: BoardViewport {
            x: 0.,
            y: 0.,
            zoom: 1.,
        },
        nodes: vec![
            BoardNode {
                id: "agent-core-main".into(),
                kind: BoardNodeKind::AgentCore,
                title: "Router · Agent Core".into(),
                subtitle: Some("并行执行核 · 实时织迹".into()),
                x: 68.,
                y: 164.,
                width: 248.,
                height: 214.,
                sovereignty: NodeSovereignty::CoOwned,
                file_path: None,
                plugin_id: None,
                plugin_object_id: None,
                worktree_branch: None,
                body: Some("从此处射出光学纤维束，连接工作区文件与插件工作室。".into()),
                author_agent: Some("Router".into()),
            },
            BoardNode {
                id: "file-readme".into(),
                kind: BoardNodeKind::FileSheet,
                title: "工作区文件 · README.md".into(),
                subtitle: Some("双击进入聚焦双工编辑".into()),
                x: 420.,
                y: 44.,
                width: 300.,
                height: 156.,
                sovereignty: NodeSovereignty::HumanOwned,
                file_path: Some("README.md".into()),
                plugin_id: None,
                plugin_object_id: None,
                worktree_branch: Some("main".into()),
                body: Some("拖动边缘端口可连线至 Agent Core；按住 Shift 框选即可将多实体注入指令台。".into()),
                author_agent: None,
            },
            BoardNode {
                id: "plugin-writer".into(),
                kind: BoardNodeKind::PluginSurface,
                title: "Writer · 稿纸工作面".into(),
                subtitle: Some("Bench 嵌入式插件".into()),
                x: 420.,
                y: 232.,
                width: 320.,
                height: 184.,
                sovereignty: NodeSovereignty::CoOwned,
                file_path: None,
                plugin_id: Some("daily.writer".into()),
                plugin_object_id: None,
                worktree_branch: None,
                body: Some("支持人工直接编辑与 Writer-Worker 协同拟态续写，点击「展开工作室」进入全屏态。".into()),
                author_agent: None,
            },
            BoardNode {
                id: "plugin-timeline".into(),
                kind: BoardNodeKind::PluginSurface,
                title: "交易 Timeline · 催化刻度".into(),
                subtitle: Some("Bench 嵌入式插件".into()),
                x: 420.,
                y: 448.,
                width: 320.,
                height: 144.,
                sovereignty: NodeSovereignty::HumanOwned,
                file_path: None,
                plugin_id: Some("daily.trading_timeline".into()),
                plugin_object_id: None,
                worktree_branch: None,
                body: Some("监控关键宏观与财报时间点，Worker 抓取的证据自动连线溯源。".into()),
                author_agent: None,
            },
            BoardNode {
                id: "plugin-short-drama".into(),
                kind: BoardNodeKind::PluginSurface,
                title: "短剧工坊 · 分镜台".into(),
                subtitle: Some("Agent 拟态分镜草案".into()),
                x: 786.,
                y: 164.,
                width: 316.,
                height: 196.,
                sovereignty: NodeSovereignty::AgentProvisional,
                file_path: None,
                plugin_id: Some("daily.short_drama".into()),
                plugin_object_id: None,
                worktree_branch: None,
                body: Some("Shot 01–02 已人工锁定；Shot 03 为 Agent 拟态草案，点击「采纳」触发激光显影定稿。".into()),
                author_agent: Some("ShortDrama-Worker".into()),
            },
        ],
        edges: vec![
            BoardEdge {
                id: "edge-core-readme".into(),
                from_node: "agent-core-main".into(),
                to_node: "file-readme".into(),
                kind: BoardEdgeKind::AgentTrace,
                label: Some("READ".into()),
                provisional: false,
            },
            BoardEdge {
                id: "edge-core-writer".into(),
                from_node: "agent-core-main".into(),
                to_node: "plugin-writer".into(),
                kind: BoardEdgeKind::DataPipe,
                label: Some("CO-WRITE".into()),
                provisional: false,
            },
            BoardEdge {
                id: "edge-core-timeline".into(),
                from_node: "agent-core-main".into(),
                to_node: "plugin-timeline".into(),
                kind: BoardEdgeKind::EvidenceLink,
                label: Some("WATCH".into()),
                provisional: false,
            },
            BoardEdge {
                id: "edge-writer-drama".into(),
                from_node: "plugin-writer".into(),
                to_node: "plugin-short-drama".into(),
                kind: BoardEdgeKind::DataPipe,
                label: Some("ADAPT".into()),
                provisional: true,
            },
        ],
    }
}

fn ensure_default_board(root: &Path) -> Result<BoardDocument, String> {
    let path = board_file(root, DEFAULT_BOARD_ID)?;
    if path.is_file() {
        return read_board_file(&path);
    }
    let seeded = default_seeded_board();
    write_board(root, &seeded)?;
    Ok(seeded)
}

fn write_board(root: &Path, doc: &BoardDocument) -> Result<(), String> {
    validate_board(doc)?;
    let path = board_file(root, &doc.id)?;
    let bytes = serde_json::to_vec_pretty(doc)
        .map_err(|e| format!("Failed to serialize board {}: {e}", doc.id))?;
    if bytes.len() as u64 > MAX_BOARD_BYTES {
        return Err("Serialized board exceeds 1 MiB limit.".into());
    }
    atomic_write(&path, bytes)
}

pub(crate) fn list(root: &Path) -> Result<Value, String> {
    let _guard = BOARD_IO_LOCK
        .lock()
        .map_err(|_| "Board storage is unavailable.".to_string())?;
    let dir = boards_dir(root)?;
    let mut summaries = Vec::new();
    if dir.is_dir() {
        let mut entries: Vec<_> = fs::read_dir(&dir)
            .map_err(|e| format!("Failed to read boards directory: {e}"))?
            .filter_map(Result::ok)
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries.into_iter().take(MAX_BOARDS) {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(doc) = read_board_file(&path) {
                summaries.push(summarize(&doc));
            }
        }
    }
    if summaries.is_empty() {
        let seeded = ensure_default_board(root)?;
        summaries.push(summarize(&seeded));
    }
    Ok(json!({ "boards": summaries }))
}

fn summarize(doc: &BoardDocument) -> BoardSummary {
    let provisional_count = doc
        .nodes
        .iter()
        .filter(|n| n.sovereignty == NodeSovereignty::AgentProvisional)
        .count();
    BoardSummary {
        id: doc.id.clone(),
        title: doc.title.clone(),
        revision: doc.revision,
        updated_at: doc.updated_at,
        node_count: doc.nodes.len(),
        edge_count: doc.edges.len(),
        provisional_count,
    }
}

pub(crate) fn get_doc(root: &Path, id: &str) -> Result<BoardDocument, String> {
    let path = board_file(root, id)?;
    if !path.is_file() {
        if id == DEFAULT_BOARD_ID {
            return ensure_default_board(root);
        }
        return Err(format!("Board {id} does not exist."));
    }
    read_board_file(&path)
}

pub(crate) fn get(root: &Path, input: Value) -> Result<Value, String> {
    let parsed: GetBoardInput = if input.is_null() {
        GetBoardInput {
            id: DEFAULT_BOARD_ID.into(),
        }
    } else {
        serde_json::from_value(input).map_err(|e| format!("Invalid board_get parameters: {e}"))?
    };
    let _guard = BOARD_IO_LOCK
        .lock()
        .map_err(|_| "Board storage is unavailable.".to_string())?;
    let doc = get_doc(root, &parsed.id)?;
    serde_json::to_value(doc).map_err(|e| e.to_string())
}

pub(crate) fn save(app: &RuntimeContext, mut doc: BoardDocument) -> Result<Value, String> {
    let root = app.store.project_root.as_path();
    {
        let _guard = BOARD_IO_LOCK
            .lock()
            .map_err(|_| "Board storage is unavailable.".to_string())?;
        let existing = board_file(root, &doc.id)
            .ok()
            .filter(|p| p.is_file())
            .and_then(|p| read_board_file(&p).ok());
        if existing.is_none() {
            let dir = boards_dir(root)?;
            let count = fs::read_dir(&dir)
                .map(|rd| rd.filter_map(Result::ok).count())
                .unwrap_or(0);
            if count >= MAX_BOARDS {
                return Err(format!(
                    "Workspace reached maximum board limit ({MAX_BOARDS})."
                ));
            }
        }
        let next_rev = existing.map_or(doc.revision.max(1), |prev| {
            prev.revision.max(doc.revision) + 1
        });
        doc.revision = next_rev;
        doc.updated_at = unix_timestamp();
        write_board(root, &doc)?;
    }
    let _ = app.emit(
        "boards://changed",
        json!({ "boardId": doc.id, "revision": doc.revision }),
    );
    serde_json::to_value(doc).map_err(|e| e.to_string())
}

pub(crate) fn delete(app: &RuntimeContext, input: DeleteBoardInput) -> Result<Value, String> {
    if input.id == DEFAULT_BOARD_ID {
        return Err("Cannot delete the primary workspace board.".into());
    }
    {
        let _guard = BOARD_IO_LOCK
            .lock()
            .map_err(|_| "Board storage is unavailable.".to_string())?;
        let path = board_file(&app.store.project_root, &input.id)?;
        if path.is_file() {
            fs::remove_file(&path).map_err(|e| format!("Failed to delete board: {e}"))?;
        }
    }
    let _ = app.emit(
        "boards://changed",
        json!({ "boardId": input.id, "deleted": true }),
    );
    Ok(json!({ "deleted": true, "id": input.id }))
}

pub(crate) fn propose(app: &RuntimeContext, input: ProposeBoardInput) -> Result<Value, String> {
    let doc = apply_proposal(&app.store.project_root, input)?;
    let _ = app.emit(
        "boards://changed",
        json!({ "boardId": doc.id, "revision": doc.revision }),
    );
    serde_json::to_value(doc).map_err(|e| e.to_string())
}

pub(crate) fn propose_from_rpc(
    root: &Path,
    plugin_id: &str,
    payload: Value,
    emit: Option<Arc<EventCallback>>,
) -> Result<Value, String> {
    let mut input: ProposeBoardInput = serde_json::from_value(payload)
        .map_err(|e| format!("Invalid board.propose payload: {e}"))?;
    if input.author_agent.is_none() {
        input.author_agent = Some(plugin_id.to_owned());
    }
    let doc = apply_proposal(root, input)?;
    if let Some(emit) = emit {
        let _ = emit(
            "boards://changed",
            json!({ "boardId": doc.id, "revision": doc.revision }),
        );
    }
    serde_json::to_value(doc).map_err(|e| e.to_string())
}

/// Applies an Agent or Plugin proposal onto a board with strict `HumanLocked` protection
/// and physics-repelled non-overlapping placement outside the Human's focus zone.
pub(crate) fn apply_proposal(
    root: &Path,
    input: ProposeBoardInput,
) -> Result<BoardDocument, String> {
    let _guard = BOARD_IO_LOCK
        .lock()
        .map_err(|_| "Board storage is unavailable.".to_string())?;
    let mut doc = get_doc(root, &input.board_id)?;
    let author = input.author_agent.unwrap_or_else(|| "Agent".into());
    let avoid = input
        .avoid_x
        .zip(input.avoid_y)
        .filter(|(x, y)| x.is_finite() && y.is_finite());

    for proposed in input.nodes {
        let width = proposed.width.unwrap_or(288.).clamp(140., 680.);
        let height = proposed.height.unwrap_or(164.).clamp(72., 520.);
        let node_id = proposed
            .id
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| format!("agent-node-{}", random_hex(8)));

        if let Some(existing) = doc.nodes.iter_mut().find(|n| n.id == node_id) {
            if existing.sovereignty == NodeSovereignty::HumanLocked {
                return Err(format!(
                    "Node '{}' is HumanLocked and cannot be modified by an agent.",
                    existing.title
                ));
            }
            existing.title = proposed.title;
            existing.subtitle = proposed.subtitle;
            existing.body = proposed.body;
            existing.sovereignty = NodeSovereignty::AgentProvisional;
            existing.author_agent = Some(author.clone());
            continue;
        }

        if doc.nodes.len() >= MAX_NODES {
            return Err(format!("Board reached maximum node limit ({MAX_NODES})."));
        }

        let preferred = proposed
            .x
            .zip(proposed.y)
            .filter(|(x, y)| x.is_finite() && y.is_finite())
            .unwrap_or((420., 220.));
        let (x, y) = find_human_safe_position(&doc.nodes, preferred, (width, height), avoid);

        doc.nodes.push(BoardNode {
            id: node_id,
            kind: proposed.kind,
            title: proposed.title,
            subtitle: proposed.subtitle,
            x,
            y,
            width,
            height,
            sovereignty: NodeSovereignty::AgentProvisional,
            file_path: proposed.file_path,
            plugin_id: proposed.plugin_id,
            plugin_object_id: proposed.plugin_object_id,
            worktree_branch: proposed.worktree_branch,
            body: proposed.body,
            author_agent: Some(author.clone()),
        });
    }

    for edge in input.edges {
        if doc.edges.len() >= MAX_EDGES {
            break;
        }
        let from_exists = doc.nodes.iter().any(|n| n.id == edge.from_node);
        let to_exists = doc.nodes.iter().any(|n| n.id == edge.to_node);
        if !from_exists || !to_exists || edge.from_node == edge.to_node {
            continue;
        }
        let edge_id = edge
            .id
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| format!("agent-edge-{}", random_hex(8)));
        if !doc.edges.iter().any(|e| e.id == edge_id) {
            doc.edges.push(BoardEdge {
                id: edge_id,
                from_node: edge.from_node,
                to_node: edge.to_node,
                kind: edge.kind,
                label: edge.label,
                provisional: true,
            });
        }
    }

    doc.revision += 1;
    doc.updated_at = unix_timestamp();
    write_board(root, &doc)?;
    Ok(doc)
}

/// Spiral physics-repelled candidate search: never overlaps existing nodes (with 28px padding)
/// and stays outside the Human's active viewport focal zone (`avoid_radius = 220px`).
fn find_human_safe_position(
    existing: &[BoardNode],
    preferred: (f32, f32),
    (w, h): (f32, f32),
    avoid_focus: Option<(f32, f32)>,
) -> (f32, f32) {
    let pad = 28.0f32;
    let fits = |cx: f32, cy: f32| -> bool {
        let overlaps_node = existing.iter().any(|node| {
            cx < node.x + node.width + pad
                && cx + w + pad > node.x
                && cy < node.y + node.height + pad
                && cy + h + pad > node.y
        });
        if overlaps_node {
            return false;
        }
        if let Some((ax, ay)) = avoid_focus {
            let center_x = cx + w * 0.5;
            let center_y = cy + h * 0.5;
            let dist = ((center_x - ax).powi(2) + (center_y - ay).powi(2)).sqrt();
            if dist < HUMAN_AVOID_RADIUS {
                return false;
            }
        }
        true
    };

    if fits(preferred.0, preferred.1) {
        return preferred;
    }

    for ring in 1..=28 {
        let radius = ring as f32 * 84.0;
        for step in 0..12 {
            let angle = (step as f32 / 12.0) * std::f32::consts::TAU;
            let cx = (preferred.0 + angle.cos() * radius).round();
            let cy = (preferred.1 + angle.sin() * radius).round();
            if fits(cx, cy) {
                return (cx, cy);
            }
        }
    }

    (preferred.0 + 360., preferred.1 + 200.)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::unique_stamp;

    fn temp_workspace() -> PathBuf {
        let root = std::env::temp_dir().join(format!("daily-boards-test-{}", unique_stamp()));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn rejects_path_traversal_and_invalid_board_ids() {
        let root = temp_workspace();
        for bad in ["", "../escape", "a/b", "a\\b", ".hidden", "has space"] {
            assert!(board_file(&root, bad).is_err(), "should reject {bad}");
        }
        assert!(board_file(&root, "main").is_ok());
        assert!(board_file(&root, "sprint_2026-q4").is_ok());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn agent_proposal_respects_human_lock_and_repels_from_overlap_and_human_focus() {
        let root = temp_workspace();
        let mut seeded = ensure_default_board(&root).unwrap();
        seeded.nodes.push(BoardNode {
            id: "locked-shot".into(),
            kind: BoardNodeKind::NoteCard,
            title: "人工锁定分镜".into(),
            subtitle: None,
            x: 100.,
            y: 100.,
            width: 240.,
            height: 140.,
            sovereignty: NodeSovereignty::HumanLocked,
            file_path: None,
            plugin_id: None,
            plugin_object_id: None,
            worktree_branch: None,
            body: Some("不可覆写".into()),
            author_agent: None,
        });
        write_board(&root, &seeded).unwrap();

        // Trying to mutate a HumanLocked node must fail.
        let blocked = apply_proposal(
            &root,
            ProposeBoardInput {
                board_id: DEFAULT_BOARD_ID.into(),
                author_agent: Some("Worker".into()),
                avoid_x: None,
                avoid_y: None,
                nodes: vec![ProposedNode {
                    id: Some("locked-shot".into()),
                    kind: BoardNodeKind::NoteCard,
                    title: "强行改写".into(),
                    subtitle: None,
                    x: None,
                    y: None,
                    width: None,
                    height: None,
                    file_path: None,
                    plugin_id: None,
                    plugin_object_id: None,
                    worktree_branch: None,
                    body: None,
                }],
                edges: vec![],
            },
        );
        assert!(blocked.is_err());

        // Proposing a new node right over the human focus point repels to safe coordinates.
        let updated = apply_proposal(
            &root,
            ProposeBoardInput {
                board_id: DEFAULT_BOARD_ID.into(),
                author_agent: Some("Research-Agent".into()),
                avoid_x: Some(500.),
                avoid_y: Some(300.),
                nodes: vec![ProposedNode {
                    id: Some("evidence-1".into()),
                    kind: BoardNodeKind::FileSheet,
                    title: "test.log 证据".into(),
                    subtitle: None,
                    x: Some(420.),
                    y: Some(232.),
                    width: Some(280.),
                    height: Some(150.),
                    file_path: Some("test.log".into()),
                    plugin_id: None,
                    plugin_object_id: None,
                    worktree_branch: None,
                    body: Some("GET /reports timed out".into()),
                }],
                edges: vec![ProposedEdge {
                    id: None,
                    from_node: "agent-core-main".into(),
                    to_node: "evidence-1".into(),
                    kind: BoardEdgeKind::EvidenceLink,
                    label: Some("EVIDENCE".into()),
                }],
            },
        )
        .unwrap();

        let placed = updated.nodes.iter().find(|n| n.id == "evidence-1").unwrap();
        assert_eq!(placed.sovereignty, NodeSovereignty::AgentProvisional);
        let center_x = placed.x + placed.width * 0.5;
        let center_y = placed.y + placed.height * 0.5;
        let dist = ((center_x - 500.).powi(2) + (center_y - 300.).powi(2)).sqrt();
        assert!(dist >= HUMAN_AVOID_RADIUS, "dist was {dist}");
        assert!(updated
            .edges
            .iter()
            .any(|e| e.to_node == "evidence-1" && e.provisional));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn consecutive_proposals_without_ids_do_not_collide_and_get_rejects_bad_params() {
        let root = temp_workspace();
        let make_input = |title: &str| ProposeBoardInput {
            board_id: DEFAULT_BOARD_ID.into(),
            author_agent: Some("Agent".into()),
            avoid_x: None,
            avoid_y: None,
            nodes: vec![ProposedNode {
                id: None,
                kind: BoardNodeKind::NoteCard,
                title: title.into(),
                subtitle: None,
                x: None,
                y: None,
                width: None,
                height: None,
                file_path: None,
                plugin_id: None,
                plugin_object_id: None,
                worktree_branch: None,
                body: None,
            }],
            edges: vec![],
        };
        let first = apply_proposal(&root, make_input("Note A")).unwrap();
        let second = apply_proposal(&root, make_input("Note B")).unwrap();
        assert_eq!(second.nodes.len(), first.nodes.len() + 1);
        assert!(second.nodes.iter().any(|n| n.title == "Note A"));
        assert!(second.nodes.iter().any(|n| n.title == "Note B"));

        assert!(get(&root, json!({"id": 12345})).is_err());
        assert!(get(&root, Value::Null).is_ok());
        let _ = fs::remove_dir_all(root);
    }
}
