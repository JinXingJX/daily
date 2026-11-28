//! Canonical spatial board document model, bounds, seed layout, and placement geometry
//! shared by `daily-desktop-runtime` and `daily-desktop-gpui`.

use serde::{Deserialize, Serialize};

pub const DEFAULT_BOARD_ID: &str = "main";
pub const MAX_BOARD_NODES: usize = 256;
pub const MAX_BOARD_EDGES: usize = 512;
pub const BOARD_MIN_ZOOM: f32 = 0.2;
pub const BOARD_MAX_ZOOM: f32 = 3.0;
pub const BOARD_UI_MIN_ZOOM: f32 = 0.35;
pub const BOARD_UI_MAX_ZOOM: f32 = 2.0;
pub const HUMAN_AVOID_RADIUS: f32 = 220.0;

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

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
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

impl BoardNode {
    pub fn input_port(&self) -> (f32, f32) {
        (self.x, self.y + self.height * 0.5)
    }

    pub fn output_port(&self) -> (f32, f32) {
        (self.x + self.width, self.y + self.height * 0.5)
    }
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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardSummary {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub updated_at: u64,
    pub node_count: usize,
    #[serde(default)]
    pub edge_count: usize,
    #[serde(default)]
    pub provisional_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BoardListResponse {
    pub boards: Vec<BoardSummary>,
}

/// Canonical seeded default board shared by backend persistence and GPUI fallback rendering.
pub fn default_seeded_board(revision: u64, updated_at: u64) -> BoardDocument {
    BoardDocument {
        id: DEFAULT_BOARD_ID.into(),
        title: "主空间画板 · Main Studio".into(),
        revision,
        updated_at,
        viewport: BoardViewport::default(),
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
                body: Some(
                    "拖动边缘端口可连线至 Agent Core；按住 Shift 框选即可将多实体注入指令台。"
                        .into(),
                ),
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
                body: Some(
                    "支持人工直接编辑与 Writer-Worker 协同拟态续写，点击「展开工作室」进入全屏态。"
                        .into(),
                ),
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
                body: Some(
                    "Shot 01–02 已人工锁定；Shot 03 为 Agent 拟态草案，点击「采纳」触发激光显影定稿。"
                        .into(),
                ),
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

impl BoardDocument {
    pub fn move_node(&mut self, id: &str, dx: f32, dy: f32) -> bool {
        if let Some(node) = self.nodes.iter_mut().find(|n| n.id == id) {
            node.x = ((node.x + dx) / 4.).round() * 4.;
            node.y = ((node.y + dy) / 4.).round() * 4.;
            true
        } else {
            false
        }
    }

    pub fn toggle_lock(&mut self, id: &str) -> bool {
        let Some(node) = self.nodes.iter_mut().find(|n| n.id == id) else {
            return false;
        };
        node.sovereignty = match node.sovereignty {
            NodeSovereignty::HumanLocked => NodeSovereignty::HumanOwned,
            _ => NodeSovereignty::HumanLocked,
        };
        true
    }

    pub fn adopt_provisional(&mut self, id: &str) -> bool {
        let Some(node) = self.nodes.iter_mut().find(|n| n.id == id) else {
            return false;
        };
        if node.sovereignty != NodeSovereignty::AgentProvisional {
            return false;
        }
        node.sovereignty = NodeSovereignty::HumanOwned;
        for edge in &mut self.edges {
            if edge.to_node == id || edge.from_node == id {
                edge.provisional = false;
            }
        }
        true
    }

    pub fn remove_node(&mut self, id: &str) -> bool {
        if let Some(pos) = self.nodes.iter().position(|n| n.id == id) {
            if self.nodes[pos].kind == BoardNodeKind::AgentCore {
                return false;
            }
            self.nodes.remove(pos);
            self.edges.retain(|e| e.from_node != id && e.to_node != id);
            true
        } else {
            false
        }
    }

    pub fn connect_nodes(
        &mut self,
        from_node: &str,
        to_node: &str,
        kind: BoardEdgeKind,
        label: Option<String>,
    ) -> bool {
        if from_node == to_node {
            return false;
        }
        let valid = self.nodes.iter().any(|n| n.id == from_node)
            && self.nodes.iter().any(|n| n.id == to_node);
        if !valid {
            return false;
        }
        if self
            .edges
            .iter()
            .any(|e| e.from_node == from_node && e.to_node == to_node)
        {
            return false;
        }
        self.edges.push(BoardEdge {
            id: format!("pipe-{from_node}-{to_node}"),
            from_node: from_node.into(),
            to_node: to_node.into(),
            kind,
            label,
            provisional: false,
        });
        true
    }

    pub fn nodes_in_world_rect(
        &self,
        min_x: f32,
        min_y: f32,
        max_x: f32,
        max_y: f32,
    ) -> Vec<String> {
        self.nodes
            .iter()
            .filter(|n| {
                n.x < max_x && n.x + n.width > min_x && n.y < max_y && n.y + n.height > min_y
            })
            .map(|n| n.id.clone())
            .collect()
    }

    /// Spiral collision-free candidate search (28px padding), optionally repelling outside a
    /// focal point (`HUMAN_AVOID_RADIUS`). Shared by backend Agent proposals and GPUI canvas.
    pub fn find_safe_slot(
        &self,
        preferred: (f32, f32),
        (w, h): (f32, f32),
        avoid_focus: Option<(f32, f32)>,
    ) -> (f32, f32) {
        let pad = 28.0f32;
        let fits = |cx: f32, cy: f32| -> bool {
            let overlaps = self.nodes.iter().any(|node| {
                cx < node.x + node.width + pad
                    && cx + w + pad > node.x
                    && cy < node.y + node.height + pad
                    && cy + h + pad > node.y
            });
            if overlaps {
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
                let cx = ((preferred.0 + angle.cos() * radius) / 4.).round() * 4.;
                let cy = ((preferred.1 + angle.sin() * radius) / 4.).round() * 4.;
                if fits(cx, cy) {
                    return (cx, cy);
                }
            }
        }
        (preferred.0 + 360., preferred.1 + 200.)
    }
}
