//! Flat Three-Form Adaptive Plugin Surfaces (Token / Bench / Studio).
//!
//! Zero drop shadows, zero fabricated placeholder data, sharp 4px architectural corners.

use crate::canvas::board_model::{BoardNode, NodeSovereignty, ZoomLod};
use crate::plugin_registry::{plugin_cat, plugin_display_name};
use crate::theme::{self, Cat};
use crate::ui;
use gpui::{div, prelude::*, px, rgb, Div, FontWeight, SharedString};

pub fn plugin_cat_for(id: Option<&str>) -> Cat {
    id.map(plugin_cat).unwrap_or(Cat::Charcoal)
}

pub fn render_plugin_bench_body(node: &BoardNode, lod: ZoomLod) -> Div {
    let t = ui::t();
    let plugin_id = node.plugin_id.as_deref().unwrap_or("");
    let display_name = plugin_display_name(plugin_id);

    if lod == ZoomLod::Macro {
        return div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(ui::mono(display_name))
            .child(sovereignty_pill(node.sovereignty));
    }

    let mut content = div().flex().flex_col().gap(px(6.));
    if let Some(subtitle) = node
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        content = content.child(ui::mono(subtitle.to_owned()));
    }
    if let Some(object_id) = node
        .plugin_object_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        content = content.child(
            div()
                .px(px(6.))
                .py(px(3.))
                .rounded(px(3.))
                .bg(rgb(t.well))
                .border_1()
                .border_color(rgb(t.line_shell))
                .font_family(theme::MONO)
                .text_size(px(10.5))
                .text_color(rgb(t.ink_2))
                .truncate()
                .child(format!("{display_name} · {object_id}")),
        );
    }
    let summary = node
        .body
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("点击「进入 ›」打开完整插件工作台。");
    content.child(
        div()
            .text_size(px(12.))
            .line_height(px(17.))
            .text_color(rgb(t.ink_2))
            .child(summary.to_owned()),
    )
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
        ("BUSY · 同步中", t.gate_cutaway)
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
                .child(ui::cat_square(plugin_cat(plugin_id), 8.))
                .child(ui::mono(SharedString::from(plugin_display_name(plugin_id)))),
        )
        .child(ui::status(word, color))
}
