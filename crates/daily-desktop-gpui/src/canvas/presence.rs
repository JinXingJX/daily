//! Dual-citizen spatial presence & off-screen Edge Tether computation.
//!
//! When an active Agent Core or AgentProvisional proposal lies outside the Human's
//! current viewport, an Edge Tether anchors along the viewport rim so the Human can
//! locate and fly to it in a single click without losing spatial bearings.

use crate::canvas::board_model::{BoardDocument, BoardNodeKind, BoardViewport, NodeSovereignty};

#[derive(Clone, Debug)]
pub struct EdgeTether {
    pub node_id: String,
    pub label: String,
    pub arrow: &'static str,
    /// Clamped screen coordinate within `[margin, view - margin]`.
    pub screen_x: f32,
    pub screen_y: f32,
}

/// Computes off-screen edge tethers for priority nodes (`AgentCore` or `AgentProvisional`).
pub fn compute_edge_tethers(
    doc: &BoardDocument,
    viewport: BoardViewport,
    view_w: f32,
    view_h: f32,
) -> Vec<EdgeTether> {
    if view_w < 120. || view_h < 120. {
        return Vec::new();
    }
    let margin = 36.0f32;
    let mut tethers = Vec::new();

    for node in &doc.nodes {
        let priority = node.kind == BoardNodeKind::AgentCore
            || node.sovereignty == NodeSovereignty::AgentProvisional;
        if !priority {
            continue;
        }
        let sx = (node.x + node.width * 0.5) * viewport.zoom + viewport.x;
        let sy = (node.y + node.height * 0.5) * viewport.zoom + viewport.y;
        let visible = sx >= 0. && sx <= view_w && sy >= 0. && sy <= view_h;
        if visible {
            continue;
        }

        let cx = view_w * 0.5;
        let cy = view_h * 0.5;
        let dx = sx - cx;
        let dy = sy - cy;
        // True 8-direction octants using tan(22.5 deg) ~= 0.414.
        let arrow = if dx.abs() > dy.abs() * 2.414 {
            if dx > 0. {
                "→"
            } else {
                "←"
            }
        } else if dy.abs() > dx.abs() * 2.414 {
            if dy > 0. {
                "↓"
            } else {
                "↑"
            }
        } else {
            match (dx > 0., dy > 0.) {
                (true, true) => "↘",
                (true, false) => "↗",
                (false, true) => "↙",
                (false, false) => "↖",
            }
        };

        tethers.push(EdgeTether {
            node_id: node.id.clone(),
            label: node.title.clone(),
            arrow,
            screen_x: sx.clamp(margin, (view_w - margin - 130.).max(margin)),
            screen_y: sy.clamp(margin, (view_h - margin - 32.).max(margin)),
        });
        if tethers.len() >= 4 {
            break;
        }
    }

    tethers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_edge_tether_for_offscreen_provisional_node() {
        let doc = crate::canvas::board_model::seeded_fallback();
        let viewport = BoardViewport {
            x: -900.,
            y: 0.,
            zoom: 1.,
        };
        let tethers = compute_edge_tethers(&doc, viewport, 800., 600.);
        assert!(tethers
            .iter()
            .any(|t| t.node_id == "agent-core-main" && t.arrow == "←"));
    }
}
