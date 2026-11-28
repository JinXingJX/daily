//! Flat Three-Form Adaptive Plugin Surfaces (Token / Bench / Studio).
//!
//! Zero drop shadows, zero thick colored header bands, sharp 4px architectural corners.

use crate::canvas::board_model::{BoardNode, NodeSovereignty, ZoomLod};
use crate::theme::{self, Cat};
use crate::ui;
use gpui::{div, prelude::*, px, rgb, Div, FontWeight, SharedString};

pub fn plugin_display_name(id: &str) -> &'static str {
    match id {
        crate::writer::ID => "Writer",
        crate::timeline::ID => "交易 Timeline",
        crate::journal::PLUGIN_ID => "日记",
        crate::short_drama::ID => "短剧工坊",
        _ => "原生扩展",
    }
}

pub fn plugin_cat_for(id: Option<&str>) -> Cat {
    id.map(theme::plugin_cat).unwrap_or(Cat::Charcoal)
}

pub fn render_plugin_bench_body(node: &BoardNode, lod: ZoomLod) -> Div {
    let t = ui::t();
    let plugin_id = node.plugin_id.as_deref().unwrap_or("");

    if lod == ZoomLod::Macro {
        return div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(ui::mono(plugin_display_name(plugin_id)))
            .child(sovereignty_pill(node.sovereignty));
    }

    match plugin_id {
        crate::short_drama::ID => {
            let shot3_draft = node.sovereignty == NodeSovereignty::AgentProvisional;
            let shot = |code: &'static str, caption: &'static str, draft: bool| {
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(6.))
                    .py(px(5.))
                    .rounded(px(3.))
                    .bg(rgb(if draft { t.tint_loom } else { t.well }))
                    .border_1()
                    .border_color(rgb(if draft { t.loom_active } else { t.line_shell }))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .font_family(theme::MONO)
                            .text_size(px(9.5))
                            .text_color(rgb(if draft { t.loom_active } else { t.ink_3 }))
                            .child(code),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(15.))
                            .text_color(rgb(t.ink))
                            .truncate()
                            .child(caption),
                    )
            };
            div()
                .flex()
                .gap(px(6.))
                .child(shot("S01 · LOCK", "雨夜广角", false))
                .child(shot("S02 · LOCK", "窗前转头", false))
                .child(shot(
                    if shot3_draft {
                        "S03 · DRAFT"
                    } else {
                        "S03 · OK"
                    },
                    "推门切入",
                    shot3_draft,
                ))
        }
        crate::timeline::ID => {
            let tick = |time: &'static str, label: &'static str, color: u32| {
                div()
                    .flex_1()
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(3.))
                    .bg(rgb(t.well))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .font_family(theme::MONO)
                            .text_size(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(color))
                            .child(time),
                    )
                    .child(
                        div()
                            .font_family(theme::MONO)
                            .text_size(px(9.5))
                            .text_color(rgb(t.ink_2))
                            .truncate()
                            .child(label),
                    )
            };
            div()
                .flex()
                .gap(px(6.))
                .child(tick("09:30", "OPEN", t.ink))
                .child(tick("13:30", "CPI", t.datum_verdigris))
                .child(tick("15:00", "CLOSE", t.gate_cutaway))
        }
        _ => div()
            .text_size(px(12.))
            .line_height(px(17.))
            .text_color(rgb(t.ink_2))
            .child(node.body.clone().unwrap_or_default()),
    }
}

pub fn sovereignty_pill(sovereignty: NodeSovereignty) -> Div {
    let t = ui::t();
    let (label, color) = match sovereignty {
        NodeSovereignty::HumanOwned => ("HUMAN", t.ink_3),
        NodeSovereignty::HumanLocked => ("LOCKED", t.signal),
        NodeSovereignty::AgentProvisional => ("DRAFT", t.loom_active),
        NodeSovereignty::CoOwned => ("SHARED", t.datum_verdigris),
    };
    div()
        .font_family(theme::MONO)
        .text_size(px(9.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(color))
        .child(label)
}

/// Slim 32px sovereignty bar for full-focus Plugin Studios.
pub fn studio_sovereignty_strip(plugin_id: &'static str, lease_busy: bool) -> Div {
    let t = ui::t();
    let (word, color) = if lease_busy {
        ("LEASE LOCKED", t.gate_cutaway)
    } else {
        ("READY", t.datum_verdigris)
    };
    div()
        .h(px(32.))
        .flex_none()
        .px(px(16.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .bg(rgb(t.shell))
        .border_b(px(1.))
        .border_color(rgb(t.line_shell))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(ui::cat_square(theme::plugin_cat(plugin_id), 8.))
                .child(ui::mono(SharedString::from(plugin_display_name(plugin_id)))),
        )
        .child(ui::status(word, color))
}
