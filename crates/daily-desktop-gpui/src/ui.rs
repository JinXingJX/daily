//! Flat architectural UI primitives for Daily.
//!
//! Compact heights (26-30px), sharp 4-6px corners, crisp 1px hairline borders,
//! zero animations, zero neumorphic drop shadows, zero bulky round pills.

use crate::theme::{self, Cat, Theme, MONO, PAPER, PAPER_INK, PAPER_INK_3, PAPER_LINE};
use gpui::{div, prelude::*, px, rgb, Div, ElementId, FontWeight, SharedString, Stateful};

pub fn t() -> &'static Theme {
    theme::current()
}

#[derive(Clone, Copy)]
enum Face {
    Secondary,
    Active,
    Primary,
    Ink,
}

fn button_in(
    t: &'static Theme,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    face: Face,
) -> Stateful<Div> {
    let base = div()
        .id(id)
        .h(px(28.))
        .px(px(10.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(4.))
        .whitespace_nowrap()
        .text_size(px(12.))
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .child(label.into());
    match face {
        Face::Secondary => base
            .text_color(rgb(t.ink))
            .bg(rgb(t.plate))
            .border_1()
            .border_color(rgb(t.line_shell))
            .hover(|s| s.bg(rgb(t.well)).border_color(rgb(t.field_edge))),
        Face::Active => base
            .text_color(rgb(t.ink))
            .font_weight(FontWeight::SEMIBOLD)
            .bg(rgb(t.well))
            .border_1()
            .border_color(rgb(t.field_edge)),
        Face::Primary | Face::Ink => base
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(t.ink_on_ink))
            .bg(rgb(t.ink))
            .border_1()
            .border_color(rgb(t.ink))
            .hover(|s| s.opacity(0.88)),
    }
}

/// Crisp flat secondary button (28px height, 4px radius, 1px hairline border).
pub fn key(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button_in(t(), id, label, Face::Secondary)
}

/// Toggleable button reflecting pressed/selected state via subtle fill & crisp border.
pub fn toggle_key(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    button_in(
        t(),
        id,
        label,
        if on { Face::Active } else { Face::Secondary },
    )
}

/// Disabled action button: quiet, flat, non-interactive.
pub fn key_off(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    let t = t();
    div()
        .id(id)
        .h(px(28.))
        .px(px(10.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(4.))
        .whitespace_nowrap()
        .text_size(px(12.))
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(t.ink_3))
        .bg(rgb(t.shell))
        .border_1()
        .border_color(rgb(t.line_shell))
        .child(label.into())
}

/// Primary high-contrast solid ink button (no gradient, no bulky pill).
pub fn dyed(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button_in(t(), id, label, Face::Primary)
}

/// Confirm action button inside approval gates.
pub fn ink_key(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button_in(t(), id, label, Face::Ink)
}

/// Secondary button on paper surfaces.
pub fn paper_key(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button_in(t(), id, label, Face::Secondary)
}

/// Compact sidebar / list navigation row (28px height, 4px radius, zero shadow).
pub fn nav_row(id: impl Into<ElementId>, current: bool) -> Stateful<Div> {
    let t = t();
    let row = div()
        .id(id)
        .w_full()
        .h(px(28.))
        .px(px(8.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .rounded(px(4.))
        .text_size(px(12.5))
        .line_height(px(18.))
        .cursor_pointer();
    if current {
        row.bg(rgb(t.well))
            .text_color(rgb(t.ink))
            .font_weight(FontWeight::SEMIBOLD)
    } else {
        row.text_color(rgb(t.ink_2))
            .hover(|s| s.bg(theme::alpha(t.well, 0.7)).text_color(rgb(t.ink)))
    }
}

/// Flat compact segmented control track (28px tall, 4px radius, 1px hairline border).
pub fn track() -> Div {
    let t = t();
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(5.))
        .bg(rgb(t.shell))
        .border_1()
        .border_color(rgb(t.line_shell))
}

pub fn segment(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    let t = t();
    let option = div()
        .id(id)
        .h(px(22.))
        .px(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(3.))
        .whitespace_nowrap()
        .text_size(px(11.5))
        .line_height(px(16.))
        .cursor_pointer()
        .child(label.into());
    if selected {
        option
            .bg(rgb(t.plate))
            .text_color(rgb(t.ink))
            .font_weight(FontWeight::SEMIBOLD)
    } else {
        option
            .text_color(rgb(t.ink_2))
            .hover(|s| s.text_color(rgb(t.ink)))
    }
}

/// Crisp monospaced data readout badge (flat, 1px border, 4px radius).
pub fn screen() -> Div {
    let t = t();
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .py(px(3.))
        .rounded(px(4.))
        .bg(rgb(t.well))
        .border_1()
        .border_color(rgb(t.line_shell))
        .text_color(rgb(t.ink))
        .font_family(MONO)
        .text_size(px(11.))
        .line_height(px(15.))
}

/// Tiny 6px static indicator dot.
pub fn led(color: u32) -> Div {
    div()
        .size(px(6.))
        .flex_none()
        .rounded(px(2.))
        .bg(rgb(color))
}

/// Static active dot (all animations intentionally removed).
pub fn led_breathing(id: impl Into<ElementId>) -> impl IntoElement {
    div().id(id).child(led(t().loom_active))
}

/// Quiet inline status: 6px marker + crisp mono label.
pub fn status(word: impl Into<SharedString>, color: u32) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .whitespace_nowrap()
        .font_family(MONO)
        .text_size(px(10.5))
        .line_height(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(color))
        .child(led(color))
        .child(word.into())
}

/// Quiet section label (11px, muted, no clutter).
pub fn label(text: impl Into<SharedString>) -> Div {
    let t = t();
    div()
        .font_family(MONO)
        .text_size(px(10.5))
        .line_height(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(t.ink_3))
        .whitespace_nowrap()
        .child(text.into())
}

/// Monospace metadata text.
pub fn mono(text: impl Into<SharedString>) -> Div {
    let t = t();
    div()
        .font_family(MONO)
        .text_size(px(11.5))
        .line_height(px(17.))
        .text_color(rgb(t.ink_2))
        .child(text.into())
}

pub fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(14.))
        .line_height(px(20.))
        .font_weight(FontWeight::SEMIBOLD)
        .truncate()
        .child(text.into())
}

pub fn muted(text: impl Into<SharedString>) -> Div {
    let t = t();
    div()
        .text_size(px(12.5))
        .line_height(px(18.))
        .text_color(rgb(t.ink_2))
        .child(text.into())
}

pub fn error(text: impl Into<SharedString>) -> Div {
    let t = t();
    div()
        .text_size(px(12.5))
        .line_height(px(18.))
        .text_color(rgb(t.status_error))
        .child(text.into())
}

/// Clean inline action link.
pub fn link(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    let t = t();
    div()
        .id(id)
        .flex_none()
        .whitespace_nowrap()
        .text_size(px(12.))
        .line_height(px(18.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(t.signal_ink))
        .cursor_pointer()
        .hover(|s| s.underline())
        .child(text.into())
}

/// Crisp 1px horizontal divider rule.
pub fn rule() -> Div {
    let t = t();
    div()
        .w_full()
        .h(px(1.))
        .flex_none()
        .bg(rgb(t.line_shell))
}

/// Full-bleed flat primary panel (zero outer border-radius, separated cleanly by 1px rules).
pub fn plate() -> Div {
    let t = t();
    div().bg(rgb(t.plate)).text_color(rgb(t.ink))
}

/// Clean bordered editorial sheet (6px radius, 1px hairline border, zero shadow).
pub fn paper() -> Div {
    let t = t();
    div()
        .flex_none()
        .bg(rgb(if t.dark { t.plate } else { PAPER }))
        .text_color(rgb(if t.dark { t.ink } else { PAPER_INK }))
        .border_1()
        .border_color(rgb(if t.dark { t.line_shell } else { PAPER_LINE }))
        .rounded(px(6.))
}

/// Clickable flat sheet row.
pub fn paper_link(id: impl Into<ElementId>) -> Stateful<Div> {
    let t = t();
    paper()
        .id(id)
        .cursor_pointer()
        .hover(|s| s.border_color(rgb(t.field_edge)).bg(rgb(t.well)))
}

pub fn chevron() -> Div {
    let t = t();
    div()
        .flex_none()
        .font_family(MONO)
        .text_size(px(12.))
        .text_color(rgb(t.ink_3))
        .child("›")
}

/// Small solid category square mark (restrained 2px radius).
pub fn cat_square(cat: Cat, size: f32) -> Div {
    let clamped = size.min(12.);
    div()
        .size(px(clamped))
        .flex_none()
        .rounded(px(2.))
        .bg(rgb(cat.main()))
}

/// Static category mark (replaces moving diagonal belt animation).
pub fn belt(id: impl Into<ElementId>, cat: Cat, width: f32, height: f32) -> impl IntoElement {
    let size = width.min(height).min(14.);
    div()
        .id(id)
        .size(px(size))
        .flex_none()
        .rounded(px(2.))
        .bg(rgb(cat.main()))
}

/// Slim top category strip (24px max, clean monochrome/accent).
pub fn band(cat: Cat, _height: f32) -> Div {
    let t = t();
    div()
        .h(px(28.))
        .w_full()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .px(px(10.))
        .bg(rgb(t.well))
        .border_b(px(1.))
        .border_color(rgb(t.line_shell))
        .text_color(rgb(t.ink))
        .font_weight(FontWeight::SEMIBOLD)
        .font_family(MONO)
        .text_size(px(11.))
        .child(cat_square(cat, 8.))
}

/// Clean inline confirmation block (no bright orange banner, 1px hairline border).
pub fn gate(title: impl Into<SharedString>) -> Div {
    let t = t();
    div()
        .flex_none()
        .rounded(px(6.))
        .bg(rgb(t.plate))
        .border_1()
        .border_color(rgb(t.gate_cutaway))
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .h(px(28.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(8.))
                .bg(rgb(t.tint_signal))
                .border_b(px(1.))
                .border_color(theme::alpha(t.gate_cutaway, 0.3))
                .font_family(MONO)
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(t.gate_cutaway))
                .child(led(t.gate_cutaway))
                .child(title.into()),
        )
}

/// Clean left-aligned user prompt surface (replaces bulky round dark chat bubble).
pub fn bubble(text: impl Into<SharedString>) -> Div {
    let t = t();
    div()
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .rounded(px(5.))
        .bg(rgb(t.well))
        .border_1()
        .border_color(rgb(t.line_shell))
        .text_color(rgb(t.ink))
        .text_size(px(13.5))
        .line_height(px(21.))
        .child(text.into())
}

/// Compact inline notice bar (no big round lamp).
pub fn notice(lamp: &'static str, warn: bool, text: impl Into<SharedString>) -> Div {
    let t = t();
    let color = if warn { t.status_error } else { t.status_online };
    div()
        .px(px(10.))
        .py(px(6.))
        .rounded(px(4.))
        .bg(rgb(if warn { t.tint_rose } else { t.tint_online }))
        .border_1()
        .border_color(theme::alpha(color, 0.35))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .font_family(MONO)
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(color))
                .child(lamp),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(rgb(t.ink))
                .child(text.into()),
        )
}

/// Slim 40px view header separated by a crisp 1px solid hairline.
pub fn view_header() -> Div {
    let t = t();
    div()
        .h(px(40.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.))
        .px(px(16.))
        .border_b(px(1.))
        .border_color(rgb(t.line_shell))
}

/// Plugin workbench header: small 10px square mark + crisp title.
pub fn workbench_header(cat: Cat, name: &'static str) -> Div {
    view_header()
        .child(cat_square(cat, 10.))
        .child(div().flex_1().min_w_0().child(heading(name)))
}

/// Short date for list rows: 2026-11-26 -> 11·26.
pub fn short_date(date: &str) -> String {
    date.get(5..10)
        .map_or_else(|| date.to_owned(), |day| day.replace('-', "·"))
}

/// Compact flat list row (36px high).
pub fn ticket_row(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    meta: impl Into<SharedString>,
) -> Stateful<Div> {
    let t = t();
    paper_link(id)
        .h(px(36.))
        .flex_none()
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(13.))
                .line_height(px(18.))
                .font_weight(FontWeight::MEDIUM)
                .child(title.into()),
        )
        .child(
            div()
                .flex_none()
                .font_family(MONO)
                .text_size(px(11.))
                .text_color(rgb(if t.dark { t.ink_2 } else { PAPER_INK_3 }))
                .child(meta.into()),
        )
        .child(chevron())
}

/// Highlighted current list item.
pub fn ticket_current(
    id: impl Into<ElementId>,
    cat: Cat,
    band_left: impl Into<SharedString>,
    band_right: impl Into<SharedString>,
    title: impl Into<SharedString>,
) -> Stateful<Div> {
    paper_link(id)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            band(cat, 28.)
                .child(div().flex_1().min_w_0().truncate().child(band_left.into()))
                .child(band_right.into()),
        )
        .child(
            div()
                .h(px(36.))
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.into()),
                )
                .child(chevron()),
        )
}

/// Static working status line.
pub fn working(id: impl Into<ElementId>, word: &'static str) -> Stateful<Div> {
    let t = t();
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.))
        .child(led(t.loom_active))
        .child(label(word))
}

/// Quiet empty state.
pub fn empty(text: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .child(muted(text))
}

/// Flat compact context reference tag (`#file`, `@plugin`) in the Omnibar.
pub fn datum_pill(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    accent: u32,
) -> Stateful<Div> {
    let t = t();
    div()
        .id(id)
        .h(px(22.))
        .px(px(7.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .rounded(px(3.))
        .bg(rgb(t.well))
        .border_1()
        .border_color(rgb(t.line_shell))
        .font_family(MONO)
        .text_size(px(11.))
        .line_height(px(14.))
        .text_color(rgb(t.ink))
        .cursor_pointer()
        .hover(|s| s.border_color(rgb(accent)))
        .child(led(accent))
        .child(text.into())
}

/// Minimal flat top-bar tab (no pills, crisp bottom underline on active).
pub fn top_tab(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    let t = t();
    let tab = div()
        .id(id)
        .h(px(36.))
        .px(px(10.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .text_size(px(12.5))
        .line_height(px(16.))
        .whitespace_nowrap()
        .cursor_pointer()
        .border_b(px(2.))
        .child(label.into());
    if selected {
        tab.font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(t.ink))
            .border_color(rgb(t.ink))
    } else {
        tab.text_color(rgb(t.ink_2))
            .border_color(theme::alpha(t.shell, 0.))
            .hover(|s| s.text_color(rgb(t.ink)))
    }
}
