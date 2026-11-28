//! GPUI Spatial Canvas adapter over canonical `daily_app_protocol::boards` types.

use crate::workspace::Project;
pub use daily_app_protocol::boards::{
    BoardDocument, BoardEdgeKind, BoardListResponse, BoardNode, BoardNodeKind, BoardSummary,
    BoardViewport, NodeSovereignty, BOARD_UI_MAX_ZOOM as MAX_ZOOM, BOARD_UI_MIN_ZOOM as MIN_ZOOM,
    DEFAULT_BOARD_ID,
};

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

pub fn seeded_fallback() -> BoardDocument {
    daily_app_protocol::boards::default_seeded_board(0, 0)
}

pub fn node_context_token(node: &BoardNode) -> String {
    if let Some(path) = &node.file_path {
        return format!("#{path}");
    }
    if let Some(plugin) = &node.plugin_id {
        return format!(
            "@{}",
            crate::surfaces::plugin_surface::plugin_display_name(plugin)
        );
    }
    format!("@{}", node.title)
}

/// Ensures each active Git Worktree checkout has a visible spatial ZoneFrame swimlane.
pub fn sync_worktree_zones(doc: &mut BoardDocument, projects: &[Project]) -> bool {
    let mut changed = false;
    for project in projects {
        for checkout in &project.checkouts {
            let zone_id = format!("wt-zone-{}", checkout.id);
            if doc.nodes.iter().any(|n| n.id == zone_id) {
                continue;
            }
            let (x, y) = doc.find_safe_slot((80., 560.), (340., 148.), None);
            doc.nodes.push(BoardNode {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_lod_and_sovereignty_transitions_work_cleanly() {
        assert_eq!(ZoomLod::from_zoom(0.45), ZoomLod::Macro);
        assert_eq!(ZoomLod::from_zoom(1.0), ZoomLod::Meso);
        assert_eq!(ZoomLod::from_zoom(1.4), ZoomLod::Micro);

        let mut doc = seeded_fallback();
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
