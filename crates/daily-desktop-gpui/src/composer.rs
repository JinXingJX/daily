use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, App, Bounds, ClipboardItem, Context,
    CursorStyle, ElementInputHandler, EntityInputHandler, FocusHandle, Font, KeyDownEvent,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, ShapedLine, TextRun, UTF16Selection, Window,
};
use std::ops::Range;

pub struct Composer {
    focus: FocusHandle,
    text: String,
    selected: Range<usize>,
    marked: Option<Range<usize>>,
    geometry: Vec<LineGeometry>,
    rows: usize,
    placeholder: &'static str,
    on_paper: bool,
    /// Multi-line fields: display rows (byte ranges) of the whole text after soft wrapping.
    layout: Vec<Range<usize>>,
    /// First visible display row.
    top: usize,
    /// Bring the cursor into view on the next paint (after typing or moving the cursor).
    follow: bool,
    /// Wheel movement not yet turned into whole rows.
    scroll: f32,
    /// Selection anchor while dragging with the mouse.
    drag: Option<usize>,
    /// Font used by the last paint, for row geometry outside painting.
    font: Option<(Font, Pixels)>,
}

const ROW: f32 = 24.;

struct LineGeometry {
    bounds: Bounds<Pixels>,
    start: usize,
    end: usize,
    shape: ShapedLine,
}

impl Composer {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            text: String::new(),
            selected: 0..0,
            marked: None,
            geometry: Vec::new(),
            rows: 1,
            placeholder: "输入消息…",
            on_paper: false,
            layout: Vec::new(),
            top: 0,
            follow: true,
            scroll: 0.,
            drag: None,
            font: None,
        }
    }

    /// Write directly on a sheet of paper (manuscripts, journal bodies): no field material,
    /// paper ink. The caller wraps it in a paper.
    pub fn on_paper(mut self) -> Self {
        self.on_paper = true;
        self
    }

    pub fn field(rows: usize, placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        Self {
            rows,
            placeholder,
            ..Self::new(cx)
        }
    }

    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.text = text;
        self.selected = self.text.len()..self.text.len();
        self.marked = None;
        self.geometry.clear();
        self.top = 0;
        self.follow = true;
        cx.notify();
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.text.clear();
        self.selected = 0..0;
        self.marked = None;
        self.top = 0;
        self.follow = true;
        cx.notify();
    }

    fn to_utf16(&self, range: Range<usize>) -> Range<usize> {
        self.text[..range.start].encode_utf16().count()
            ..self.text[..range.end].encode_utf16().count()
    }

    fn byte_range(&self, range: Range<usize>) -> Range<usize> {
        byte_offset(&self.text, range.start)..byte_offset(&self.text, range.end.max(range.start))
    }

    fn replace(&mut self, range: Option<Range<usize>>, text: &str) -> Range<usize> {
        let old = range
            .map(|range| self.byte_range(range))
            .or(self.marked.clone())
            .unwrap_or_else(|| self.selected.clone());
        self.text.replace_range(old.clone(), text);
        let inserted = old.start..old.start + text.len();
        self.selected = inserted.end..inserted.end;
        self.marked = None;
        self.follow = true;
        inserted
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let shortcut = event.keystroke.modifiers.platform || event.keystroke.modifiers.control;
        if self.marked.is_some() {
            return;
        }
        if shortcut {
            match key {
                "a" => self.selected = 0..self.text.len(),
                "c" | "x" => {
                    if !self.selected.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            self.text[self.selected.clone()].into(),
                        ));
                        if key == "x" {
                            self.replace(None, "");
                        }
                    }
                }
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        self.replace(None, &text);
                    }
                }
                _ => return,
            }
        } else {
            let start = self.selected.start;
            let end = self.selected.end;
            let previous = self.text[..start]
                .char_indices()
                .next_back()
                .map_or(0, |(index, _)| index);
            let next = end + self.text[end..].chars().next().map_or(0, char::len_utf8);
            match key {
                "left" => {
                    let target = if start == end { previous } else { start };
                    self.selected = target..target;
                }
                "right" => {
                    let target = if start == end { next } else { end };
                    self.selected = target..target;
                }
                "home" => self.selected = 0..0,
                "end" => self.selected = self.text.len()..self.text.len(),
                "backspace" | "delete" => {
                    if self.selected.is_empty() {
                        self.selected = if key == "backspace" {
                            previous..start
                        } else {
                            end..next
                        };
                    }
                    self.replace(None, "");
                }
                "up" | "down" if self.rows > 1 => {
                    let down = key == "down";
                    let target = self
                        .row_target(end, down, window)
                        .unwrap_or_else(|| vertical_target(&self.text, end, down));
                    self.selected = target..target;
                }
                "enter" if self.rows > 1 || event.keystroke.modifiers.shift => {
                    self.replace(None, "\n");
                }
                _ => return,
            }
        }
        self.follow = true;
        window.notify_text_input_changed(&self.focus);
        cx.stop_propagation();
        cx.notify();
    }
}

fn byte_offset(text: &str, utf16_offset: usize) -> usize {
    let mut utf16 = 0;
    for (index, ch) in text.char_indices() {
        utf16 += ch.len_utf16();
        if utf16 > utf16_offset {
            return index;
        }
    }
    text.len()
}

impl EntityInputHandler for Composer {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = self.byte_range(range);
        *actual = Some(self.to_utf16(bytes.clone()));
        Some(self.text[bytes].to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.to_utf16(self.selected.clone()),
            reversed: false,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = self.byte_range(range);
        self.follow = true;
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.text.encode_utf16().count())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone().map(|range| self.to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(range, text);
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inserted = self.replace(range, text);
        if let Some(selection) = selection {
            self.selected = inserted.start + byte_offset(text, selection.start)
                ..inserted.start + byte_offset(text, selection.end.max(selection.start));
        }
        self.marked = (!inserted.is_empty()).then_some(inserted);
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.byte_range(range);
        let line = self
            .geometry
            .iter()
            .find(|line| (line.start..=line.end).contains(&range.start))?;
        let left = line.bounds.left() + line.shape.x_for_index(range.start - line.start);
        let right =
            line.bounds.left() + line.shape.x_for_index(range.end.min(line.end) - line.start);
        Some(Bounds::from_corners(
            point(left, line.bounds.top()),
            point(right.max(left + px(1.)), line.bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        location: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let index = self.index_at(location)?;
        Some(self.to_utf16(index..index).start)
    }
}

fn vertical_target(text: &str, cursor: usize, down: bool) -> usize {
    let start = text[..cursor].rfind('\n').map_or(0, |index| index + 1);
    let col = text[start..cursor].chars().count();
    let next_start = if down {
        let Some(end) = text[cursor..].find('\n') else {
            return cursor;
        };
        cursor + end + 1
    } else {
        if start == 0 {
            return cursor;
        }
        text[..start - 1].rfind('\n').map_or(0, |index| index + 1)
    };
    let slice = text[next_start..].split('\n').next().unwrap_or_default();
    next_start
        + slice
            .char_indices()
            .nth(col)
            .map_or(slice.len(), |(index, _)| index)
}

impl Composer {
    /// Byte index under a point; outside the rows it snaps to the nearest row.
    fn index_at(&self, location: Point<Pixels>) -> Option<usize> {
        let distance = |line: &LineGeometry| {
            let y = f32::from(location.y);
            let top = f32::from(line.bounds.top());
            let bottom = f32::from(line.bounds.bottom());
            if y < top {
                top - y
            } else {
                (y - bottom).max(0.)
            }
        };
        let (slot, line) = self
            .geometry
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))?;
        let index = line.start
            + line
                .shape
                .closest_index_for_x(location.x - line.bounds.left())
                .min(line.end - line.start);
        let wraps = self
            .geometry
            .get(slot + 1)
            .is_some_and(|next| next.start == line.end);
        Some(self.stay_on_row(line.start..line.end, index, wraps))
    }

    /// A wrapped row ends where the next one starts; keep the cursor on the row it was put on.
    fn stay_on_row(&self, row: Range<usize>, index: usize, wraps: bool) -> usize {
        if wraps && index == row.end && row.end > row.start {
            self.text[..row.end]
                .char_indices()
                .next_back()
                .map_or(row.start, |(previous, _)| previous.max(row.start))
        } else {
            index
        }
    }

    /// Up / down by display row, keeping the horizontal position.
    fn row_target(&self, cursor: usize, down: bool, window: &mut Window) -> Option<usize> {
        let (font, font_size) = self.font.clone()?;
        let valid = |row: &Range<usize>| {
            row.end <= self.text.len()
                && self.text.is_char_boundary(row.start)
                && self.text.is_char_boundary(row.end)
        };
        if !self.layout.iter().all(valid) {
            return None;
        }
        let current = row_of(&self.layout, cursor);
        let target = if down {
            current + 1
        } else {
            current.checked_sub(1)?
        };
        let row = self.layout.get(current)?.clone();
        let next = self.layout.get(target)?.clone();
        let x = shape_text(window, &font, font_size, &self.text[row.clone()], 0)
            .x_for_index(cursor.saturating_sub(row.start).min(row.len()));
        let index = next.start
            + shape_text(window, &font, font_size, &self.text[next.clone()], 0)
                .closest_index_for_x(x)
                .min(next.len());
        let wraps = self
            .layout
            .get(target + 1)
            .is_some_and(|after| after.start == next.end);
        Some(self.stay_on_row(next, index, wraps))
    }

    fn paint(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        focused: bool,
        cx: &mut App,
    ) -> Vec<LineGeometry> {
        let style = window.text_style();
        let font = style.font();
        let font_size = style.font_size.to_pixels(window.rem_size());
        self.font = Some((font.clone(), font_size));
        let t = crate::ui::t();
        let (ink, hint) = if self.on_paper {
            (crate::theme::PAPER_INK, crate::theme::PAPER_INK_3)
        } else {
            (t.ink, t.ink_2)
        };
        let cursor = self.selected.end;
        let empty = self.text.is_empty();
        let cursor_color = crate::theme::color(ink);
        let selection_color = crate::theme::alpha(t.signal, 0.25);

        if self.rows == 1 {
            // One line: no wrapping, scroll sideways to keep the cursor in view.
            let text = if empty {
                self.placeholder.to_owned()
            } else {
                self.text.replace(['\r', '\n'], " ")
            };
            let shape = shape_text(
                window,
                &font,
                font_size,
                &text,
                if empty { hint } else { ink },
            );
            let mut origin = point(bounds.left(), bounds.top());
            if !empty {
                let overflow = shape.x_for_index(cursor) - bounds.size.width + px(18.);
                origin.x -= overflow.max(px(0.));
            }
            let end = self.text.len();
            let (from, to) = (self.selected.start.min(end), self.selected.end.min(end));
            if focused {
                let (left, right) = if empty {
                    (px(0.), px(0.))
                } else {
                    (shape.x_for_index(from), shape.x_for_index(to))
                };
                window.paint_quad(fill(
                    Bounds::new(
                        point(origin.x + left, origin.y),
                        size((right - left).max(px(1.)), px(ROW)),
                    ),
                    if from == to {
                        cursor_color
                    } else {
                        selection_color
                    },
                ));
            }
            let _ = shape.paint(origin, px(ROW), gpui::TextAlign::Left, None, window, cx);
            return vec![LineGeometry {
                bounds: Bounds::new(origin, size(bounds.size.width, px(ROW))),
                start: 0,
                end: if empty { 0 } else { end },
                shape,
            }];
        }

        // Several lines: soft-wrap every paragraph to the field's width.
        let width = (f32::from(bounds.size.width) - 2.).max(24.);
        let mut layout = Vec::new();
        let mut offset = 0;
        for raw in self.text.split('\n') {
            let line = raw.replace('\r', " ");
            let shape = shape_text(window, &font, font_size, &line, ink);
            let positions = glyph_positions(&shape);
            let line_width = f32::from(shape.width());
            let x_at = |index: usize| x_before(&positions, index, line_width);
            layout.extend(
                wrap_line(&line, width, x_at)
                    .into_iter()
                    .map(|row| offset + row.start..offset + row.end),
            );
            offset += raw.len() + 1;
        }
        let current = row_of(&layout, cursor);
        if self.follow {
            if current < self.top {
                self.top = current;
            } else if current >= self.top + self.rows {
                self.top = current + 1 - self.rows;
            }
            self.follow = false;
        }
        self.top = self.top.min(layout.len().saturating_sub(self.rows));

        let visible = self.top..layout.len().min(self.top + self.rows);
        let mut geometry = Vec::with_capacity(visible.len());
        for (slot, index) in visible.enumerate() {
            let row = layout[index].clone();
            let shape = if empty {
                shape_text(window, &font, font_size, self.placeholder, hint)
            } else {
                shape_text(window, &font, font_size, &self.text[row.clone()], ink)
            };
            let origin = point(bounds.left(), bounds.top() + px(slot as f32 * ROW));
            let from = self.selected.start.max(row.start);
            let to = self.selected.end.min(row.end);
            let cursor_here = index == current && self.selected.is_empty();
            if focused && (from < to || cursor_here) {
                let (left, right) = if empty {
                    (px(0.), px(0.))
                } else {
                    (
                        shape.x_for_index(from - row.start),
                        shape.x_for_index(to - row.start),
                    )
                };
                window.paint_quad(fill(
                    Bounds::new(
                        point(origin.x + left, origin.y),
                        size((right - left).max(px(1.)), px(ROW)),
                    ),
                    if from == to {
                        cursor_color
                    } else {
                        selection_color
                    },
                ));
            }
            let _ = shape.paint(origin, px(ROW), gpui::TextAlign::Left, None, window, cx);
            geometry.push(LineGeometry {
                bounds: Bounds::new(origin, size(bounds.size.width, px(ROW))),
                start: row.start,
                end: row.end,
                shape,
            });
        }
        self.layout = layout;
        geometry
    }
}

fn shape_text(
    window: &mut Window,
    font: &Font,
    font_size: Pixels,
    text: &str,
    color: u32,
) -> ShapedLine {
    let text = text.replace(['\r', '\n'], " ");
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color: rgb(color).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(text.into(), font_size, &[run], None)
}

/// (byte index, pen x) of every glyph, in byte order.
fn glyph_positions(shape: &ShapedLine) -> Vec<(usize, f32)> {
    let mut positions: Vec<_> = shape
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter())
        .map(|glyph| (glyph.index, f32::from(glyph.position.x)))
        .collect();
    positions.sort_by_key(|(index, _)| *index);
    positions
}

/// Pen position before byte `index`: where the first glyph at or after it starts.
fn x_before(positions: &[(usize, f32)], index: usize, width: f32) -> f32 {
    let at = positions.partition_point(|(glyph, _)| *glyph < index);
    positions.get(at).map_or(width, |(_, x)| *x)
}

/// Splits one paragraph into display rows no wider than `width`. Every row holds at least one
/// character; a cut inside a Latin word moves back to the last space. CJK may break anywhere.
fn wrap_line(text: &str, width: f32, x_at: impl Fn(usize) -> f32) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    if text.is_empty() {
        rows.push(0..0);
        return rows;
    }
    let total = x_at(text.len());
    let mut start = 0;
    while start < text.len() {
        let origin = x_at(start);
        if total - origin <= width {
            rows.push(start..text.len());
            break;
        }
        let mut end = start;
        for (offset, ch) in text[start..].char_indices() {
            let next = start + offset + ch.len_utf8();
            if x_at(next) - origin > width {
                break;
            }
            end = next;
        }
        if end == start {
            end = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
        let inside_word = text[..end]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
            && text[end..]
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphanumeric());
        if inside_word {
            if let Some(space) = text[start..end].rfind(' ').filter(|space| *space > 0) {
                end = start + space + 1;
            }
        }
        // Spaces at a break hang at the end of the row, so no row starts with one.
        end += text[end..].len() - text[end..].trim_start_matches(' ').len();
        rows.push(start..end);
        start = end;
    }
    rows
}

/// The display row a byte index is shown on: at a wrap boundary that is the next row.
fn row_of(layout: &[Range<usize>], index: usize) -> usize {
    layout
        .iter()
        .rposition(|row| row.start <= index)
        .unwrap_or(0)
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let composer = cx.entity();
        let t = crate::ui::t();
        let focused = self.focus.is_focused(window);
        let surface = div();
        let surface = if self.on_paper {
            surface
        } else {
            surface
                .bg(rgb(t.plate))
                .border_1()
                .border_color(if focused {
                    crate::theme::color(t.ink)
                } else {
                    crate::theme::color(t.line_shell)
                })
                .rounded(px(5.))
                .px(px(10.))
                .py(px(6.))
        };
        // A clipped field may otherwise be squeezed below its rows inside a scrolling column.
        let padding = if self.on_paper { 0. } else { 12. };
        surface
            .min_h(px(ROW * self.rows as f32 + padding))
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .overflow_hidden()
            .on_key_down(cx.listener(Self::handle_key))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    if let Some(index) = this.index_at(event.position) {
                        this.drag = Some(index);
                        this.selected = index..index;
                        this.follow = true;
                        window.notify_text_selection_changed(&this.focus);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                let Some(anchor) = this.drag else {
                    return;
                };
                if event.pressed_button != Some(gpui::MouseButton::Left) {
                    this.drag = None;
                    return;
                }
                if let Some(index) = this.index_at(event.position) {
                    let selected = anchor.min(index)..anchor.max(index);
                    if selected != this.selected {
                        this.selected = selected;
                        this.follow = true;
                        window.notify_text_selection_changed(&this.focus);
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .when(self.rows > 1, |field| {
                field.on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, cx| {
                    this.scroll -= f32::from(event.delta.pixel_delta(px(ROW)).y);
                    let steps = (this.scroll / ROW).trunc();
                    if steps != 0. {
                        this.scroll -= steps * ROW;
                        let last = this.layout.len().saturating_sub(this.rows) as f32;
                        this.top = (this.top as f32 + steps).clamp(0., last) as usize;
                        this.follow = false;
                        cx.notify();
                    }
                }))
            })
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx: &mut App| {
                        let focus = composer.update(cx, |input, cx| {
                            let focus = input.focus.clone();
                            input.geometry =
                                input.paint(bounds, window, focus.is_focused(window), cx);
                            focus
                        });
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, composer.clone()),
                            cx,
                        );
                    },
                )
                .w_full()
                .h(px(ROW * self.rows as f32)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{byte_offset, row_of, wrap_line};

    /// ASCII is 1 unit wide, everything else 2 — enough to check wrapping without a font.
    fn widths(text: &str) -> impl Fn(usize) -> f32 + '_ {
        move |index| {
            text[..index]
                .chars()
                .map(|ch| if ch.is_ascii() { 1. } else { 2. })
                .sum()
        }
    }

    #[test]
    fn wrapping_keeps_latin_words_whole_and_breaks_cjk_anywhere() {
        let text = "hello brave new world";
        let rows = wrap_line(text, 8., widths(text));
        let parts: Vec<_> = rows.iter().map(|row| &text[row.clone()]).collect();
        assert_eq!(parts, ["hello ", "brave ", "new ", "world"]);
        let rows = wrap_line(text, 11., widths(text));
        let parts: Vec<_> = rows.iter().map(|row| &text[row.clone()]).collect();
        assert_eq!(parts, ["hello brave ", "new world"]);

        let text = "雨后的地铁站很安静";
        let rows = wrap_line(text, 8., widths(text));
        let parts: Vec<_> = rows.iter().map(|row| &text[row.clone()]).collect();
        assert_eq!(parts, ["雨后的地", "铁站很安", "静"]);
    }

    #[test]
    fn wrapping_always_makes_progress_and_covers_the_text() {
        let text = "x超长";
        let rows = wrap_line(text, 0.5, widths(text));
        assert_eq!(rows.first().unwrap().start, 0);
        assert_eq!(rows.last().unwrap().end, text.len());
        assert!(rows.windows(2).all(|pair| pair[0].end == pair[1].start));
        let empty = wrap_line("", 10., |_| 0.);
        assert!(empty.len() == 1 && empty[0] == (0..0));
    }

    #[test]
    fn a_cursor_at_a_wrap_boundary_shows_on_the_next_row() {
        let layout = [0..6, 6..12, 13..13];
        assert_eq!(row_of(&layout, 3), 0);
        assert_eq!(row_of(&layout, 6), 1);
        assert_eq!(row_of(&layout, 12), 1);
        assert_eq!(row_of(&layout, 13), 2);
    }

    #[test]
    fn native_input_offsets_never_split_unicode() {
        let text = "a文🙂z";
        assert_eq!(byte_offset(text, 1), 1);
        assert_eq!(byte_offset(text, 2), 4);
        assert_eq!(byte_offset(text, 3), 4);
        assert_eq!(byte_offset(text, 4), 8);
        assert_eq!(byte_offset(text, 99), text.len());
    }
}
