//! Spatial Board document model mirrored 1:1 with `daily-desktop-runtime::boards`.

use crate::workspace::Project;
use serde::{Deserialize, Serialize};

pub const DEFAULT_BOARD_ID: &str = "main";
pub const MIN_ZOOM: f32 = 0.35;
pub const MAX_ZOOM: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomLod {
    /// `< 0.58x`: Topology view (titles, category marks, live fiber flows, status lamps).
    Macro,
    /// `0.58x .. 1.25x`: Default co-working Bench density.
    Meso,
    /// `>= 1.25x`: High-clarity close inspection.
    Micro,
}

impl ZoomLod {
    pub fn from_zoom(zoom: f32) -> Self {
        if zoom < 0.58 {
            Self::Macro
        } else if zoom < 1.25 {
            Self::Meso
        } else {
            Self::Micro
        }
    }
}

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
    pub fn context_token(&self) -> String {
        if let Some(path) = &self.file_path {
            return format!("#{path}");
        }
        if let Some(plugin) = &self.plugin_id {
            return format!("@{}", crate::surfaces::plugin_surface::plugin_display_name(plugin));
        }
        format!("@{}", self.title)
    }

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

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardSummary {
    pub id: String,
    pub title: String,
    pub node_count: usize,
}

#[derive(Deserialize)]
pub struct BoardListResponse {
    pub boards: Vec<BoardSummary>,
}

impl BoardDocument {
    pub fn seeded_fallback() -> Self {
        Self {
            id: DEFAULT_BOARD_ID.into(),
            title: "主空间画板 · Main Studio".into(),
            revision: 0,
            updated_at: 0,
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
                    body: Some("拖动右侧端口可磁吸连线；按住 Shift 框选即可将多实体注入指令台。".into()),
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
                    plugin_id: Some(crate::writer::ID.into()),
                    plugin_object_id: None,
                    worktree_branch: None,
                    body: Some("暖档案稿纸工作面，支持人工直编与 Worker 拟态续写。".into()),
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
                    plugin_id: Some(crate::timeline::ID.into()),
                    plugin_object_id: None,
                    worktree_branch: None,
                    body: Some("监控关键宏观与财报时间点，Worker 抓取证据自动连线溯源。".into()),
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
                    plugin_id: Some(crate::short_drama::ID.into()),
                    plugin_object_id: None,
                    worktree_branch: None,
                    body: Some("Shot 01–02 已人工锁定；Shot 03 待采纳显影。".into()),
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
            id: format!("pipe-{}-{}", from_node, to_node),
            from_node: from_node.into(),
            to_node: to_node.into(),
            kind,
            label,
            provisional: false,
        });
        true
    }

    pub fn nodes_in_world_rect(&self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> Vec<String> {
        self.nodes
            .iter()
            .filter(|n| {
                n.x < max_x && n.x + n.width > min_x && n.y < max_y && n.y + n.height > min_y
            })
            .map(|n| n.id.clone())
            .collect()
    }

    pub fn find_safe_slot(&self, preferred: (f32, f32), (w, h): (f32, f32)) -> (f32, f32) {
        let pad = 28.0f32;
        let fits = |cx: f32, cy: f32| {
            !self.nodes.iter().any(|node| {
                cx < node.x + node.width + pad
                    && cx + w + pad > node.x
                    && cy < node.y + node.height + pad
                    && cy + h + pad > node.y
            })
        };
        if fits(preferred.0, preferred.1) {
            return preferred;
        }
        for ring in 1..=20 {
            let r = ring as f32 * 88.0;
            for step in 0..12 {
                let a = (step as f32 / 12.) * std::f32::consts::TAU;
                let cx = ((preferred.0 + a.cos() * r) / 4.).round() * 4.;
                let cy = ((preferred.1 + a.sin() * r) / 4.).round() * 4.;
                if fits(cx, cy) {
                    return (cx, cy);
                }
            }
        }
        (preferred.0 + 340., preferred.1 + 180.)
    }

    /// Ensures each active Git Worktree checkout has a visible spatial ZoneFrame swimlane.
    pub fn sync_worktree_zones(&mut self, projects: &[Project]) -> bool {
        let mut changed = false;
        for project in projects {
            for checkout in &project.checkouts {
                let zone_id = format!("wt-zone-{}", checkout.id);
                if self.nodes.iter().any(|n| n.id == zone_id) {
                    continue;
                }
                let (x, y) = self.find_safe_slot((80., 560.), (340., 148.));
                self.nodes.push(BoardNode {
                    id: zone_id,
                    kind: BoardNodeKind::ZoneFrame,
                    title: format!("Worktree · {}", checkout.branch),
                    subtitle: Some(project.name.clone()),
                    x,
                    y,
                    width: 340.,
                    height: 148.,
                    sovereignty: NodeSovereignty::CoOwned,
                    file_path: None,
                    plugin_id: None,
                    plugin_object_id: None,
                    worktree_branch: Some(checkout.branch.clone()),
                    body: Some("隔离分支空间泳道：拖入文件或从 Agent Core 接线以并行重构。".into()),
                    author_agent: None,
                });
                changed = true;
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_lod_and_sovereignty_transitions_work_cleanly() {
        assert_eq!(ZoomLod::from_zoom(0.45), ZoomLod::Macro);
        assert_eq!(ZoomLod::from_zoom(1.0), ZoomLod::Meso);
        assert_eq!(ZoomLod::from_zoom(1.4), ZoomLod::Micro);

        let mut doc = BoardDocument::seeded_fallback();
        assert!(doc.adopt_provisional("plugin-short-drama"));
        assert_eq!(
            doc.nodes
                .iter()
                .find(|n| n.id == "plugin-short-drama")
                .unwrap()
                .sovereignty,
            NodeSovereignty::HumanOwned
        );
        assert!(doc.toggle_lock("file-readme"));
        assert_eq!(
            doc.nodes
                .iter()
                .find(|n| n.id == "file-readme")
                .unwrap()
                .sovereignty,
            NodeSovereignty::HumanLocked
        );
        let hits = doc.nodes_in_world_rect(400., 30., 760., 430.);
        assert!(hits.contains(&"file-readme".to_string()));
        assert!(hits.contains(&"plugin-writer".to_string()));
    }
}
