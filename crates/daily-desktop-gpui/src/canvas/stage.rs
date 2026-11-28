//! Minimalist flat GPUI Spatial Canvas (zero animations, zero heavy cards, crisp 1px hairlines).
//!
//! Supports pan/zoom with semantic LOD, direct drag with 4px grid snap, port-to-port wiring,
//! Shift+Drag lasso selection, HumanLocked protection, and instant adoption of Agent drafts.

use crate::canvas::board_model::{
    BoardDocument, BoardEdgeKind, BoardNode, BoardNodeKind, BoardViewport, NodeSovereignty,
    ZoomLod, MAX_ZOOM, MIN_ZOOM,
};
use crate::canvas::presence::compute_edge_tethers;
use crate::plugin_registry::plugin_cat;
use crate::surfaces::plugin_surface::{render_plugin_bench_body, sovereignty_pill};
use crate::theme::{self, alpha};
use crate::ui;
use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, Bounds, Context, EventEmitter, FontWeight,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point,
    ScrollEvent, SharedString, Window,
};
use std::collections::HashSet;

#[derive(Clone, Debug)]
pub struct PinSpec {
    pub kind: BoardNodeKind,
    pub title: String,
    pub subtitle: Option<String>,
    pub file_path: Option<String>,
    pub plugin_id: Option<String>,
    pub body: Option<String>,
}

#[derive(Clone, Debug)]
pub enum CanvasStageEvent {
    SaveBoard(BoardDocument),
    FocusFile(String),
    FocusPlugin(String),
    LassoContext(Vec<String>),
}

#[derive(Clone)]
enum DragMode {
    Pan {
        last_x: f32,
        last_y: f32,
    },
    Node {
        node_id: String,
        last_x: f32,
        last_y: f32,
    },
    Lasso {
        start_x: f32,
        start_y: f32,
        curr_x: f32,
        curr_y: f32,
    },
    Wire {
        from_id: String,
        curr_x: f32,
        curr_y: f32,
    },
}

pub struct CanvasStage {
    board: BoardDocument,
    vp: BoardViewport,
    drag: Option<DragMode>,
    lasso_tool: bool,
    selected: HashSet<String>,
    agent_watching_path: Option<String>,
    last_view_size: (f32, f32),
    last_bounds_origin: (f32, f32),
}

impl EventEmitter<CanvasStageEvent> for CanvasStage {}

impl CanvasStage {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        let board = super::board_model::seeded_fallback();
        let vp = board.viewport;
        Self {
            board,
            vp,
            drag: None,
            lasso_tool: false,
            selected: HashSet::new(),
            agent_watching_path: None,
            last_view_size: (1024., 680.),
            last_bounds_origin: (0., 0.),
        }
    }

    pub fn board(&self) -> &BoardDocument {
        &self.board
    }

    pub fn set_board(&mut self, incoming: BoardDocument, cx: &mut Context<Self>) {
        if incoming.id == self.board.id && incoming.revision < self.board.revision {
            return;
        }
        let switched = incoming.id != self.board.id;
        self.board = incoming;
        if switched {
            self.vp = BoardViewport {
                x: self.board.viewport.x,
                y: self.board.viewport.y,
                zoom: self.board.viewport.zoom.clamp(MIN_ZOOM, MAX_ZOOM),
            };
            self.selected.clear();
            self.drag = None;
        }
        cx.notify();
    }

    pub fn sync_agent_state(&mut self, watching_path: Option<String>, cx: &mut Context<Self>) {
        if self.agent_watching_path != watching_path {
            self.agent_watching_path = watching_path;
            cx.notify();
        }
    }

    pub fn sync_worktrees(
        &mut self,
        projects: &[crate::workspace::Project],
        cx: &mut Context<Self>,
    ) {
        if super::board_model::sync_worktree_zones(&mut self.board, projects) {
            self.persist(cx);
        }
    }

    pub fn pin_node(&mut self, spec: PinSpec, cx: &mut Context<Self>) {
        let (w, h) = match spec.kind {
            BoardNodeKind::PluginSurface => (296., 148.),
            BoardNodeKind::FileSheet => (280., 136.),
            _ => (248., 116.),
        };
        let center_wx = (self.last_view_size.0 * 0.5 - self.vp.x) / self.vp.zoom;
        let center_wy = (self.last_view_size.1 * 0.5 - self.vp.y) / self.vp.zoom;
        let (x, y) =
            self.board
                .find_safe_slot((center_wx - w * 0.5, center_wy - h * 0.5), (w, h), None);
        let id = format!("pin-{}", uuid::Uuid::new_v4().simple());
        self.board.nodes.push(BoardNode {
            id: id.clone(),
            kind: spec.kind,
            title: spec.title,
            subtitle: spec.subtitle,
            x,
            y,
            width: w,
            height: h,
            sovereignty: NodeSovereignty::HumanOwned,
            file_path: spec.file_path,
            plugin_id: spec.plugin_id,
            plugin_object_id: None,
            worktree_branch: None,
            body: spec.body,
            author_agent: None,
        });
        self.selected.clear();
        self.selected.insert(id.clone());
        self.center_on_node(&id, cx);
        self.persist(cx);
    }

    pub fn toggle_lock_selected(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.selected.iter().cloned().collect();
        let mut changed = false;
        for id in ids {
            changed |= self.board.toggle_lock(&id);
        }
        if changed {
            self.persist(cx);
        }
    }

    pub fn zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        let old = self.vp.zoom;
        let next = (old * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let cx_s = self.last_view_size.0 * 0.5;
        let cy_s = self.last_view_size.1 * 0.5;
        let wx = (cx_s - self.vp.x) / old;
        let wy = (cy_s - self.vp.y) / old;
        self.vp.zoom = next;
        self.vp.x = cx_s - wx * next;
        self.vp.y = cy_s - wy * next;
        cx.notify();
    }

    pub fn reset_view(&mut self, cx: &mut Context<Self>) {
        self.vp = BoardViewport {
            x: 24.,
            y: 24.,
            zoom: 1.,
        };
        cx.notify();
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if !self.selected.is_empty() || self.drag.is_some() {
            self.selected.clear();
            self.drag = None;
            cx.notify();
        }
    }

    pub fn center_on_node(&mut self, node_id: &str, cx: &mut Context<Self>) {
        let Some(node) = self.board.nodes.iter().find(|n| n.id == node_id) else {
            return;
        };
        let z = self.vp.zoom.clamp(0.8, 1.1);
        self.vp.zoom = z;
        self.vp.x = self.last_view_size.0 * 0.5 - (node.x + node.width * 0.5) * z;
        self.vp.y = self.last_view_size.1 * 0.5 - (node.y + node.height * 0.5) * z;
        cx.notify();
    }

    fn local_point(&self, window_pos: Point<Pixels>) -> (f32, f32) {
        (
            f32::from(window_pos.x) - self.last_bounds_origin.0,
            f32::from(window_pos.y) - self.last_bounds_origin.1,
        )
    }

    fn screen_to_world(&self, sx: f32, sy: f32) -> (f32, f32) {
        (
            (sx - self.vp.x) / self.vp.zoom,
            (sy - self.vp.y) / self.vp.zoom,
        )
    }

    fn persist(&mut self, cx: &mut Context<Self>) {
        self.board.viewport = self.vp;
        cx.emit(CanvasStageEvent::SaveBoard(self.board.clone()));
        cx.notify();
    }

    fn on_backdrop_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (lx, ly) = self.local_point(event.position);
        if event.modifiers.shift || self.lasso_tool {
            self.drag = Some(DragMode::Lasso {
                start_x: lx,
                start_y: ly,
                curr_x: lx,
                curr_y: ly,
            });
        } else {
            self.selected.clear();
            self.drag = Some(DragMode::Pan {
                last_x: lx,
                last_y: ly,
            });
        }
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mode) = self.drag.clone() else {
            return;
        };
        let (lx, ly) = self.local_point(event.position);
        match mode {
            DragMode::Pan { last_x, last_y } => {
                self.vp.x += lx - last_x;
                self.vp.y += ly - last_y;
                self.drag = Some(DragMode::Pan {
                    last_x: lx,
                    last_y: ly,
                });
                cx.notify();
            }
            DragMode::Node {
                node_id,
                last_x,
                last_y,
            } => {
                let zoom = self.vp.zoom.max(0.1);
                if self
                    .board
                    .move_node(&node_id, (lx - last_x) / zoom, (ly - last_y) / zoom)
                {
                    self.drag = Some(DragMode::Node {
                        node_id,
                        last_x: lx,
                        last_y: ly,
                    });
                } else {
                    self.drag = None;
                }
                cx.notify();
            }
            DragMode::Lasso {
                start_x, start_y, ..
            } => {
                self.drag = Some(DragMode::Lasso {
                    start_x,
                    start_y,
                    curr_x: lx,
                    curr_y: ly,
                });
                cx.notify();
            }
            DragMode::Wire { from_id, .. } => {
                self.drag = Some(DragMode::Wire {
                    from_id,
                    curr_x: lx,
                    curr_y: ly,
                });
                cx.notify();
            }
        }
    }

    fn on_mouse_up(&mut self, _event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(mode) = self.drag.take() else {
            return;
        };
        match mode {
            DragMode::Node { .. } => self.persist(cx),
            DragMode::Lasso {
                start_x,
                start_y,
                curr_x,
                curr_y,
            } => {
                let (wx0, wy0) = self.screen_to_world(start_x.min(curr_x), start_y.min(curr_y));
                let (wx1, wy1) = self.screen_to_world(start_x.max(curr_x), start_y.max(curr_y));
                let hits = self.board.nodes_in_world_rect(wx0, wy0, wx1, wy1);
                self.selected = hits.iter().cloned().collect();
                if !hits.is_empty() {
                    let tokens = self
                        .board
                        .nodes
                        .iter()
                        .filter(|n| self.selected.contains(&n.id))
                        .map(super::board_model::node_context_token)
                        .collect();
                    cx.emit(CanvasStageEvent::LassoContext(tokens));
                }
                cx.notify();
            }
            DragMode::Wire {
                from_id,
                curr_x,
                curr_y,
            } => {
                let (wx, wy) = self.screen_to_world(curr_x, curr_y);
                if let Some(to_id) = resolve_wire_target(&self.board, &from_id, wx, wy) {
                    if self
                        .board
                        .connect_nodes(&from_id, &to_id, BoardEdgeKind::DataPipe, None)
                    {
                        self.persist(cx);
                    }
                }
                cx.notify();
            }
            DragMode::Pan { .. } => cx.notify(),
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(24.));
        let dx = f32::from(delta.x);
        let dy = f32::from(delta.y);
        if event.modifiers.platform || event.modifiers.control {
            self.zoom_by((1. + dy * 0.004).clamp(0.84, 1.18), cx);
        } else {
            self.vp.x += dx;
            self.vp.y += dy;
            cx.notify();
        }
    }

    fn render_node(&self, node: &BoardNode, lod: ZoomLod, cx: &Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let vp = self.vp;
        let sx = node.x * vp.zoom + vp.x;
        let sy = node.y * vp.zoom + vp.y;
        let sw = (node.width * vp.zoom).max(120.);
        let sh = (node.height * vp.zoom).max(48.);
        let selected = self.selected.contains(&node.id);
        let provisional = node.sovereignty == NodeSovereignty::AgentProvisional;
        let locked = node.sovereignty == NodeSovereignty::HumanLocked;
        let node_id = node.id.clone();

        let watched = node.file_path.as_deref().is_some_and(|fp| {
            self.agent_watching_path
                .as_deref()
                .is_some_and(|hint| fp == hint || fp.ends_with(hint) || hint.ends_with(fp))
        });

        let border_col = if selected {
            t.ink
        } else if watched || provisional {
            t.loom_active
        } else if locked {
            t.signal
        } else {
            t.line_shell
        };

        let bg_col = match node.kind {
            BoardNodeKind::ZoneFrame => t.shell,
            _ => t.plate,
        };

        let lock_id = node.id.clone();
        let adopt_id = node.id.clone();
        let discard_id = node.id.clone();
        let file_open = node.file_path.clone();
        let plugin_open = node.plugin_id.clone();

        let header = div()
            .h(px(28.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(6.))
            .border_b(px(1.))
            .border_color(rgb(t.line_shell))
            .when(node.kind == BoardNodeKind::PluginSurface, |h| {
                h.child(ui::cat_square(
                    node.plugin_id
                        .as_deref()
                        .map_or(theme::Cat::Charcoal, plugin_cat),
                    8.,
                ))
            })
            .when(node.kind == BoardNodeKind::AgentCore, |h| {
                h.child(ui::led(t.loom_active))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.ink))
                    .child(node.title.clone()),
            )
            .child(sovereignty_pill(node.sovereignty));

        let mut body = div().flex_1().p(px(10.)).flex().flex_col().gap(px(6.));

        match node.kind {
            BoardNodeKind::PluginSurface => {
                body = body.child(render_plugin_bench_body(node, lod));
            }
            BoardNodeKind::FileSheet => {
                if let Some(fp) = &node.file_path {
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(ui::mono(fp.clone()))
                            .when(watched, |r| r.child(ui::status("READING", t.loom_active))),
                    );
                }
                if lod != ZoomLod::Macro {
                    if let Some(text) = &node.body {
                        body = body.child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .text_color(rgb(t.ink_2))
                                .child(text.clone()),
                        );
                    }
                }
            }
            _ => {
                if lod != ZoomLod::Macro {
                    if let Some(text) = &node.body {
                        body = body.child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .text_color(rgb(t.ink_2))
                                .child(text.clone()),
                        );
                    }
                }
            }
        }

        if lod != ZoomLod::Macro {
            let mut footer = div()
                .mt_auto()
                .pt(px(4.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.));

            let mut left = div().flex().items_center().gap(px(6.));
            if provisional {
                left = left
                    .child(
                        ui::dyed(SharedString::from(format!("adopt-{}", node.id)), "采纳")
                            .h(px(22.))
                            .px(px(8.))
                            .text_size(px(11.))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.board.adopt_provisional(&adopt_id) {
                                    this.persist(cx);
                                }
                            })),
                    )
                    .child(
                        ui::key(SharedString::from(format!("discard-{}", node.id)), "移除")
                            .h(px(22.))
                            .px(px(8.))
                            .text_size(px(11.))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.board.remove_node(&discard_id) {
                                    this.persist(cx);
                                }
                            })),
                    );
            } else if node.kind != BoardNodeKind::AgentCore {
                left = left.child(
                    div()
                        .id(SharedString::from(format!("lock-{}", node.id)))
                        .cursor_pointer()
                        .font_family(theme::MONO)
                        .text_size(px(10.5))
                        .text_color(rgb(if locked { t.signal } else { t.ink_3 }))
                        .hover(|s| s.text_color(rgb(t.ink)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.board.toggle_lock(&lock_id) {
                                this.persist(cx);
                            }
                        }))
                        .child(if locked { "已锁定" } else { "锁定" }),
                );
            }

            let mut right = div().flex().items_center().gap(px(6.));
            if let Some(fp) = file_open {
                right = right.child(
                    ui::link(
                        SharedString::from(format!("open-file-{}", node.id)),
                        "打开 ›",
                    )
                    .text_size(px(11.))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(CanvasStageEvent::FocusFile(fp.clone()));
                    })),
                );
            } else if let Some(pid) = plugin_open {
                right = right.child(
                    ui::link(
                        SharedString::from(format!("open-plugin-{}", node.id)),
                        "进入 ›",
                    )
                    .text_size(px(11.))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(CanvasStageEvent::FocusPlugin(pid.clone()));
                    })),
                );
            }

            footer = footer.child(left).child(right);
            body = body.child(footer);
        }

        // Minimal 8px right-edge port handle for connecting pipes.
        let wire_from_id = node.id.clone();
        let port = div()
            .id(SharedString::from(format!("wire-out-{}", node.id)))
            .absolute()
            .right(px(-4.))
            .top(gpui::relative(0.5))
            .mt(px(-4.))
            .size(px(8.))
            .rounded(px(2.))
            .bg(rgb(t.plate))
            .border_1()
            .border_color(rgb(t.ink_2))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let (lx, ly) = this.local_point(event.position);
                    this.drag = Some(DragMode::Wire {
                        from_id: wire_from_id.clone(),
                        curr_x: lx,
                        curr_y: ly,
                    });
                    cx.notify();
                }),
            );

        div()
            .id(SharedString::from(format!("board-node-{}", node.id)))
            .absolute()
            .left(px(sx))
            .top(px(sy))
            .w(px(sw))
            .min_h(px(sh))
            .rounded(px(4.))
            .bg(rgb(bg_col))
            .border_1()
            .when(node.kind == BoardNodeKind::ZoneFrame || provisional, |el| {
                el.border_dashed()
            })
            .border_color(rgb(border_col))
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let (lx, ly) = this.local_point(event.position);
                    if !event.modifiers.shift {
                        this.selected.clear();
                    }
                    this.selected.insert(node_id.clone());
                    this.drag = Some(DragMode::Node {
                        node_id: node_id.clone(),
                        last_x: lx,
                        last_y: ly,
                    });
                    cx.notify();
                }),
            )
            .child(header)
            .child(body)
            .child(port)
    }
}

impl Render for CanvasStage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let vp = self.vp;
        let lod = ZoomLod::from_zoom(vp.zoom);
        let board_for_paint = self.board.clone();
        let drag_snapshot = self.drag.clone();
        let entity_for_bounds = cx.entity();

        let backdrop = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let ox = f32::from(bounds.left());
                let oy = f32::from(bounds.top());
                entity_for_bounds.update(cx, |stage, _| {
                    stage.last_view_size = (w, h);
                    stage.last_bounds_origin = (ox, oy);
                });
                paint_backdrop(
                    bounds,
                    &board_for_paint,
                    vp,
                    drag_snapshot.as_ref(),
                    t,
                    window,
                );
            },
        )
        .absolute()
        .inset_0();

        let (view_w, view_h) = self.last_view_size;
        let visible_nodes: Vec<&BoardNode> = self
            .board
            .nodes
            .iter()
            .filter(|node| {
                let sx = node.x * vp.zoom + vp.x;
                let sy = node.y * vp.zoom + vp.y;
                let sw = node.width * vp.zoom;
                let sh = node.height * vp.zoom;
                sx + sw >= -120. && sx <= view_w + 120. && sy + sh >= -120. && sy <= view_h + 120.
            })
            .collect();

        let tethers = compute_edge_tethers(&self.board, vp, view_w, view_h);

        let hud = div()
            .absolute()
            .bottom(px(12.))
            .left(px(12.))
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(4.))
            .bg(rgb(t.plate))
            .border_1()
            .border_color(rgb(t.line_shell))
            .child(
                ui::track()
                    .child(
                        ui::segment("tool-pan", "拖曳", !self.lasso_tool).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.lasso_tool = false;
                                cx.notify();
                            },
                        )),
                    )
                    .child(ui::segment("tool-lasso", "框选", self.lasso_tool).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.lasso_tool = true;
                            cx.notify();
                        }),
                    )),
            )
            .child(
                ui::key("zoom-out", "−")
                    .h(px(24.))
                    .px(px(7.))
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_by(0.86, cx))),
            )
            .child(
                div()
                    .id("zoom-reset")
                    .px(px(4.))
                    .cursor_pointer()
                    .font_family(theme::MONO)
                    .text_size(px(11.))
                    .text_color(rgb(t.ink_2))
                    .on_click(cx.listener(|this, _, _, cx| this.reset_view(cx)))
                    .child(format!("{:.0}%", vp.zoom * 100.)),
            )
            .child(
                ui::key("zoom-in", "+")
                    .h(px(24.))
                    .px(px(7.))
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_by(1.16, cx))),
            )
            .child(
                ui::key("canvas-add-note", "+ 便签")
                    .h(px(24.))
                    .px(px(8.))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.pin_node(
                            PinSpec {
                                kind: BoardNodeKind::NoteCard,
                                title: "便签".into(),
                                subtitle: None,
                                file_path: None,
                                plugin_id: None,
                                body: Some("按住 Shift 框选节点可附加到当前对话上下文。".into()),
                            },
                            cx,
                        );
                    })),
            );

        div()
            .id("spatial-canvas-stage")
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .bg(rgb(t.canvas_ground))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_backdrop_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(backdrop)
            .children(
                visible_nodes
                    .into_iter()
                    .map(|node| self.render_node(node, lod, cx)),
            )
            .children(tethers.into_iter().map(|tether| {
                let target_id = tether.node_id.clone();
                div()
                    .id(SharedString::from(format!("tether-{}", tether.node_id)))
                    .absolute()
                    .left(px(tether.screen_x))
                    .top(px(tether.screen_y))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(4.))
                    .bg(rgb(t.plate))
                    .border_1()
                    .border_color(rgb(t.line_shell))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .font_family(theme::MONO)
                    .text_size(px(10.5))
                    .text_color(rgb(t.ink_2))
                    .hover(|s| s.text_color(rgb(t.ink)).border_color(rgb(t.ink)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.center_on_node(&target_id, cx);
                    }))
                    .child(tether.arrow)
                    .child(tether.label)
            }))
            .child(hud)
    }
}

fn resolve_wire_target(board: &BoardDocument, from_id: &str, wx: f32, wy: f32) -> Option<String> {
    if !board.nodes.iter().any(|node| node.id == from_id) {
        return None;
    }
    board
        .nodes
        .iter()
        .filter(|node| node.id != from_id)
        .find(|node| {
            let (ix, iy) = node.input_port();
            ((ix - wx).powi(2) + (iy - wy).powi(2)).sqrt() < 56.
                || (wx >= node.x
                    && wx <= node.x + node.width
                    && wy >= node.y
                    && wy <= node.y + node.height)
        })
        .map(|node| node.id.clone())
}

fn paint_backdrop(
    bounds: Bounds<Pixels>,
    board: &BoardDocument,
    vp: BoardViewport,
    drag: Option<&DragMode>,
    t: &'static theme::Theme,
    window: &mut Window,
) {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < 16. || h < 16. {
        return;
    }
    let ox = f32::from(bounds.left());
    let oy = f32::from(bounds.top());

    // Subtle 1px dot grid.
    let step = 28.0 * vp.zoom;
    let dot_hex = t.canvas_dot;
    if step >= 14.0 {
        let sx = vp.x.rem_euclid(step);
        let sy = vp.y.rem_euclid(step);
        let mut y = sy;
        while y < h {
            let mut x = sx;
            while x < w {
                window.paint_quad(fill(
                    Bounds::new(point(px(ox + x), px(oy + y)), size(px(1.), px(1.))),
                    alpha(dot_hex, 0.75),
                ));
                x += step;
            }
            y += step;
        }
    }

    // Crisp 1px single-hairline cubic Bezier edges (no visual clutter).
    for edge in &board.edges {
        let (Some(from), Some(to)) = (
            board.nodes.iter().find(|n| n.id == edge.from_node),
            board.nodes.iter().find(|n| n.id == edge.to_node),
        ) else {
            continue;
        };
        let (fx, fy) = from.output_port();
        let (tx, ty) = to.input_port();
        let p0 = point(px(ox + fx * vp.zoom + vp.x), px(oy + fy * vp.zoom + vp.y));
        let p3 = point(px(ox + tx * vp.zoom + vp.x), px(oy + ty * vp.zoom + vp.y));
        let line_hex = if edge.provisional {
            t.loom_active
        } else {
            t.canvas_edge
        };
        paint_hairline_curve(p0, p3, line_hex, edge.provisional, window);
    }

    // Live wiring preview.
    if let Some(DragMode::Wire {
        from_id,
        curr_x,
        curr_y,
    }) = drag
    {
        if let Some(from) = board.nodes.iter().find(|node| node.id == *from_id) {
            let (fx, fy) = from.output_port();
            let p0 = point(px(ox + fx * vp.zoom + vp.x), px(oy + fy * vp.zoom + vp.y));
            let p3 = point(px(ox + *curr_x), px(oy + *curr_y));
            paint_hairline_curve(p0, p3, t.signal, false, window);
        }
    }

    // Shift+Drag lasso rectangle.
    if let Some(DragMode::Lasso {
        start_x,
        start_y,
        curr_x,
        curr_y,
    }) = drag
    {
        let left = ox + start_x.min(*curr_x);
        let top = oy + start_y.min(*curr_y);
        let lw = (*curr_x - *start_x).abs().max(2.);
        let lh = (*curr_y - *start_y).abs().max(2.);
        let lasso_hex = t.signal;
        window.paint_quad(fill(
            Bounds::new(point(px(left), px(top)), size(px(lw), px(lh))),
            alpha(lasso_hex, 0.08),
        ));
        let mut rim = PathBuilder::stroke(px(1.));
        rim.move_to(point(px(left), px(top)));
        rim.line_to(point(px(left + lw), px(top)));
        rim.line_to(point(px(left + lw), px(top + lh)));
        rim.line_to(point(px(left), px(top + lh)));
        rim.line_to(point(px(left), px(top)));
        if let Ok(path) = rim.build() {
            window.paint_path(path, alpha(lasso_hex, 0.75));
        }
    }
}

fn paint_hairline_curve(
    p0: Point<Pixels>,
    p3: Point<Pixels>,
    color_hex: u32,
    dashed: bool,
    window: &mut Window,
) {
    let x0 = f32::from(p0.x);
    let y0 = f32::from(p0.y);
    let x3 = f32::from(p3.x);
    let y3 = f32::from(p3.y);
    let span = ((x3 - x0).abs() * 0.45).max(48.);
    let c1x = x0 + span;
    let c2x = x3 - span;
    let eval = |t: f32| -> Point<Pixels> {
        let it = 1. - t;
        let x = it * it * it * x0 + 3. * it * it * t * c1x + 3. * it * t * t * c2x + t * t * t * x3;
        let y = it * it * it * y0 + 3. * it * it * t * y0 + 3. * it * t * t * y3 + t * t * t * y3;
        point(px(x), px(y))
    };

    if dashed {
        for d in 0..12 {
            let t0 = d as f32 / 12.;
            let t1 = (d as f32 + 0.45) / 12.;
            let mut b = PathBuilder::stroke(px(1.0));
            b.move_to(eval(t0));
            b.line_to(eval((t0 + t1) * 0.5));
            b.line_to(eval(t1));
            if let Ok(path) = b.build() {
                window.paint_path(path, alpha(color_hex, 0.7));
            }
        }
    } else {
        let mut b = PathBuilder::stroke(px(1.1));
        for i in 0..=20 {
            let pt = eval(i as f32 / 20.);
            if i == 0 {
                b.move_to(pt);
            } else {
                b.line_to(pt);
            }
        }
        if let Ok(path) = b.build() {
            window.paint_path(path, alpha(color_hex, 0.85));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_wire_target;
    use crate::canvas::board_model::seeded_fallback;

    #[test]
    fn wire_resolution_uses_stable_node_ids_across_reordering_and_removal() {
        let mut board = seeded_fallback();
        let from_id = board.nodes[0].id.clone();
        let target_id = board.nodes[1].id.clone();
        let (tx, ty) = board.nodes[1].input_port();

        // Reorder nodes mid-drag: ID lookup must still resolve the intended target.
        board.nodes.reverse();
        assert_eq!(
            resolve_wire_target(&board, &from_id, tx, ty).as_deref(),
            Some(target_id.as_str())
        );

        // If the origin node was removed concurrently, wiring aborts cleanly.
        board.nodes.retain(|node| node.id != from_id);
        assert_eq!(resolve_wire_target(&board, &from_id, tx, ty), None);
    }
}
