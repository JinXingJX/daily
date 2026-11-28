use crate::sidecar::Sidecar;
use alacritty_terminal::{
    event::{Event, EventListener},
    grid::{Dimensions, Scroll},
    term::{cell::Flags, Config, TermMode},
    vte::ansi::{self, Color, NamedColor},
    Term,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use gpui::{
    canvas, div, point, prelude::*, px, rgb, size, Bounds, Context, ElementInputHandler,
    EntityInputHandler, FocusHandle, KeyDownEvent, Pixels, Point, UTF16Selection, Window,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::ops::Range;
use std::sync::{Arc, Mutex};
use tokio::{runtime::Handle, sync::mpsc};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSession {
    pub id: String,
    pub title: String,
    pub status: String,
    pub cols: u16,
    pub rows: u16,
    pub program: Option<String>,
    pub session_id: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedTerminal {
    pub session_id: String,
    pub project_id: String,
    pub cwd: String,
    pub title: String,
    pub program: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeQuota {
    pub updated_at: i64,
    pub windows: Vec<crate::codex::QuotaWindow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalOutput {
    pub id: String,
    pub start_offset: u64,
    pub data_base64: String,
}

impl TerminalOutput {
    pub fn end_offset(&self) -> u64 {
        let padding = usize::from(self.data_base64.ends_with('='))
            + usize::from(self.data_base64.ends_with("=="));
        self.start_offset + (self.data_base64.len() / 4 * 3).saturating_sub(padding) as u64
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalHistory {
    pub start_offset: u64,
    pub end_offset: u64,
    pub data_base64: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GridSize {
    rows: usize,
    cols: usize,
}

impl Dimensions for GridSize {
    fn columns(&self) -> usize {
        self.cols
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn total_lines(&self) -> usize {
        self.rows
    }
}

#[derive(Default)]
struct Replies(Arc<Mutex<Vec<String>>>);

impl EventListener for Replies {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(text) = event {
            if let Ok(mut replies) = self.0.lock() {
                replies.push(text);
            }
        }
    }
}

enum Input {
    Write(String),
    Resize(GridSize),
}

pub struct TerminalView {
    focus: FocusHandle,
    terminal: Term<Replies>,
    parser: ansi::Processor,
    replies: Arc<Mutex<Vec<String>>>,
    input: mpsc::Sender<Input>,
    marked: String,
    offset: Option<u64>,
    size: GridSize,
    error: Option<String>,
}

impl TerminalView {
    pub fn new(
        session: &TerminalSession,
        backend: Sidecar,
        background: &Handle,
        cx: &mut Context<Self>,
    ) -> Self {
        let size = GridSize {
            rows: session.rows.into(),
            cols: session.cols.into(),
        };
        let replies = Replies::default();
        let (input, mut queue) = mpsc::channel::<Input>(128);
        let errors = cx.weak_entity();
        let id = session.id.clone();
        let writer = background.spawn(async move {
            while let Some(input) = queue.recv().await {
                let (method, params) = match input {
                    Input::Write(data) => (
                        "terminal_write",
                        json!({ "input": { "id": id, "data": data } }),
                    ),
                    Input::Resize(size) => (
                        "terminal_resize",
                        json!({ "input": { "id": id, "cols": size.cols, "rows": size.rows } }),
                    ),
                };
                if let Err(error) = backend.call::<Value>(method, params).await {
                    return Some(error);
                }
            }
            None
        });
        cx.spawn(async move |_, cx| {
            if let Ok(Some(error)) = writer.await {
                let _ = errors.update(cx, |view, cx| {
                    view.error = Some(error);
                    cx.notify();
                });
            }
        })
        .detach();

        Self {
            focus: cx.focus_handle(),
            parser: ansi::Processor::new(),
            replies: replies.0.clone(),
            terminal: Term::new(Config::default(), &size, replies),
            input,
            marked: String::new(),
            offset: None,
            size,
            error: None,
        }
    }

    pub fn focus(&self) -> &FocusHandle {
        &self.focus
    }

    pub fn offset(&self) -> u64 {
        self.offset.unwrap_or(0)
    }

    /// Returns false when some bytes are absent and a fresh history snapshot is needed.
    pub fn output(&mut self, output: TerminalOutput, cx: &mut Context<Self>) -> bool {
        let Some(next) = self.offset else {
            return false;
        };
        let Ok(bytes) = STANDARD.decode(output.data_base64) else {
            return false;
        };
        let Some(unseen) = unseen_bytes(next, output.start_offset, &bytes) else {
            return false;
        };
        if !unseen.is_empty() {
            self.parse(unseen);
            self.offset = Some(output.start_offset + bytes.len() as u64);
            self.flush_replies(cx);
            cx.notify();
        }
        true
    }

    pub fn restore(&mut self, history: TerminalHistory, cx: &mut Context<Self>) {
        let Ok(bytes) = STANDARD.decode(history.data_base64) else {
            return;
        };
        if history.start_offset.checked_add(bytes.len() as u64) != Some(history.end_offset) {
            return;
        }
        if let Some(offset) = self.offset {
            if offset >= history.end_offset {
                return;
            }
            if let Some(bytes) = unseen_bytes(offset, history.start_offset, &bytes) {
                self.parse(bytes);
                self.offset = Some(history.end_offset);
                self.flush_replies(cx);
                cx.notify();
                return;
            }
        }
        self.terminal = Term::new(Config::default(), &self.size, Replies(self.replies.clone()));
        self.parser = ansi::Processor::new();
        self.parse(&bytes);
        self.offset = Some(history.end_offset);
        if let Ok(mut replies) = self.replies.lock() {
            replies.clear();
        }
        cx.notify();
    }

    fn parse(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.terminal, bytes);
    }

    fn flush_replies(&mut self, cx: &mut Context<Self>) {
        let replies = self
            .replies
            .lock()
            .map(|mut replies| std::mem::take(&mut *replies))
            .unwrap_or_default();
        for reply in replies {
            self.send(reply, cx);
        }
    }

    fn send(&mut self, text: String, cx: &mut Context<Self>) {
        if let Err(error) = self.input.try_send(Input::Write(text)) {
            self.error = Some(format!("无法写入终端：{error}"));
            cx.notify();
        }
    }

    fn fit(&mut self, size: GridSize, cx: &mut Context<Self>) {
        if self.size != size && self.input.try_send(Input::Resize(size)).is_ok() {
            self.size = size;
            self.terminal.resize(size);
            cx.notify();
        }
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.marked.is_empty() {
            return;
        }
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let modifiers = &stroke.modifiers;
        let application_cursor = self.terminal.mode().contains(TermMode::APP_CURSOR);
        let text = if (modifiers.platform || (modifiers.control && modifiers.shift)) && key == "v" {
            let Some(text) = cx.read_from_clipboard().and_then(|value| value.text()) else {
                return;
            };
            if self.terminal.mode().contains(TermMode::BRACKETED_PASTE) {
                format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""))
            } else {
                text.replace("\r\n", "\r").replace('\n', "\r")
            }
        } else if modifiers.control && key.len() == 1 && key.as_bytes()[0].is_ascii_lowercase() {
            char::from(key.as_bytes()[0] - b'a' + 1).to_string()
        } else {
            match key {
                "up" => if application_cursor {
                    "\x1bOA"
                } else {
                    "\x1b[A"
                }
                .into(),
                "down" => if application_cursor {
                    "\x1bOB"
                } else {
                    "\x1b[B"
                }
                .into(),
                "right" => if application_cursor {
                    "\x1bOC"
                } else {
                    "\x1b[C"
                }
                .into(),
                "left" => if application_cursor {
                    "\x1bOD"
                } else {
                    "\x1b[D"
                }
                .into(),
                "enter" => "\r".into(),
                "escape" => "\x1b".into(),
                "backspace" => "\x7f".into(),
                "tab" if modifiers.shift => "\x1b[Z".into(),
                "tab" => "\t".into(),
                "delete" => "\x1b[3~".into(),
                "home" => "\x1b[H".into(),
                "end" => "\x1b[F".into(),
                "pageup" => "\x1b[5~".into(),
                "pagedown" => "\x1b[6~".into(),
                _ => return,
            }
        };
        self.send(text, cx);
        self.terminal.scroll_display(Scroll::Bottom);
        cx.stop_propagation();
        cx.notify();
    }
}

fn unseen_bytes(next: u64, start: u64, bytes: &[u8]) -> Option<&[u8]> {
    let consumed = next.checked_sub(start)?;
    Some(&bytes[consumed.min(bytes.len() as u64) as usize..])
}

fn palette(color: Color, default: u32) -> u32 {
    const ANSI: [u32; 16] = [
        0x282522, 0xaa392d, 0x527033, 0x966517, 0x335f97, 0x80558f, 0x35716e, 0xd1c8ba, 0x777069,
        0xc85045, 0x668946, 0xa57827, 0x4977ae, 0x9565a7, 0x498c87, 0xfffbf3,
    ];
    match color {
        Color::Spec(color) => u32::from_be_bytes([0, color.r, color.g, color.b]),
        Color::Named(NamedColor::Foreground | NamedColor::Background | NamedColor::Cursor) => {
            default
        }
        Color::Named(color) => ANSI.get(color as usize).copied().unwrap_or(default),
        Color::Indexed(index @ 0..=15) => ANSI[index as usize],
        Color::Indexed(index @ 16..=231) => {
            let index = u32::from(index) - 16;
            let level = |value| if value == 0 { 0 } else { 55 + value * 40 };
            (level(index / 36) << 16) | (level(index / 6 % 6) << 8) | level(index % 6)
        }
        Color::Indexed(index) => (8 + (u32::from(index) - 232) * 10) * 0x010101,
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        (!self.marked.is_empty()).then(|| self.marked.clone())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.marked.encode_utf16().count();
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.marked.is_empty()).then(|| 0..self.marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked.clear();
        if !text.is_empty() {
            self.send(text.to_owned(), cx);
        }
        self.terminal.scroll_display(Scroll::Bottom);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = text.to_owned();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let point = self.terminal.renderable_content().cursor.point;
        Some(Bounds::new(
            gpui::point(
                element.origin.x + px(point.column.0 as f32 * 7.8),
                element.origin.y + px(point.line.0.max(0) as f32 * 18.),
            ),
            size(px(8.), px(18.)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.terminal.renderable_content();
        let cursor = content.cursor.point;
        let cursor_visible =
            content.display_offset == 0 && content.mode.contains(TermMode::SHOW_CURSOR);
        let mut grid = div().flex().flex_col().gap_0();
        let mut row = div().flex().h(px(18.));
        let mut run = String::new();
        let mut style = (0x2a2723, 0xfbf8f0, false);
        for item in content.display_iter {
            let cell = item.cell;
            if !cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                let mut foreground = palette(cell.fg, 0x2a2723);
                let mut background = palette(cell.bg, 0xfbf8f0);
                if cell.flags.contains(Flags::INVERSE) || (cursor_visible && item.point == cursor) {
                    std::mem::swap(&mut foreground, &mut background);
                }
                let cell_style = (foreground, background, cell.flags.contains(Flags::BOLD));
                if cell_style != style && !run.is_empty() {
                    row = row.child(text_run(std::mem::take(&mut run), style));
                }
                style = cell_style;
                run.push(if cell.flags.contains(Flags::HIDDEN) {
                    ' '
                } else {
                    cell.c
                });
                if let Some(marks) = cell.zerowidth() {
                    run.extend(marks);
                }
            }
            if item.point.column.0 + 1 == self.size.cols {
                if !run.is_empty() {
                    row = row.child(text_run(std::mem::take(&mut run), style));
                }
                grid = grid.child(std::mem::replace(&mut row, div().flex().h(px(18.))));
            }
        }

        let entity = cx.entity();
        let focus = self.focus.clone();
        let grid_size = self.size;
        let input_surface = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let font = window.text_style().font();
                let cell = window
                    .text_system()
                    .em_advance(window.text_system().resolve_font(&font), px(13.))
                    .unwrap_or(px(7.8));
                let available = bounds.size;
                let next = GridSize {
                    cols: ((f32::from(available.width - px(16.)) / f32::from(cell)) as usize)
                        .clamp(20, 500),
                    rows: ((f32::from(available.height - px(16.)) / 18.) as usize).clamp(5, 200),
                };
                let input_bounds = Bounds::new(
                    point(bounds.left() + px(8.), bounds.top() + px(8.)),
                    bounds.size,
                );
                window.handle_input(
                    &focus,
                    ElementInputHandler::new(input_bounds, entity.clone()),
                    cx,
                );
                if next != grid_size {
                    window.defer(cx, move |_, cx| {
                        entity.update(cx, |terminal, cx| terminal.fit(next, cx))
                    });
                }
            },
        )
        .absolute()
        .size_full()
        .top_0()
        .left_0();
        div()
            .id("terminal-content")
            .relative()
            .child(input_surface)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(18.));
                let delta = f32::from(delta.y) / 18.;
                this.terminal.scroll_display(Scroll::Delta(
                    delta.signum() as i32 * delta.abs().ceil() as i32,
                ));
                cx.notify();
            }))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| window.focus(&this.focus, cx)),
            )
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(crate::theme::PAPER))
            .border_1()
            .border_color(rgb(crate::theme::PAPER_LINE))
            .rounded(px(6.))
            .p(px(10.))
            .font_family(crate::theme::MONO)
            .text_size(px(13.))
            .line_height(px(18.))
            .child(grid)
            .when(!self.marked.is_empty(), |element| {
                element.child(
                    div()
                        .absolute()
                        .bottom_1()
                        .left_2()
                        .px_2()
                        .bg(rgb(crate::theme::PAPER_TINT_SIGNAL))
                        .text_color(rgb(crate::theme::PAPER_INK))
                        .child(self.marked.clone()),
                )
            })
            .when_some(self.error.clone(), |element, error| {
                element.child(
                    div()
                        .text_color(rgb(crate::theme::PAPER_ERROR))
                        .child(error),
                )
            })
    }
}

fn text_run(text: String, (fg, bg, bold): (u32, u32, bool)) -> gpui::Div {
    div()
        .text_color(rgb(fg))
        .bg(rgb(bg))
        .whitespace_nowrap()
        .when(bold, |element| element.font_weight(gpui::FontWeight::BOLD))
        .child(text)
}

#[cfg(test)]
mod tests {
    use super::unseen_bytes;

    #[test]
    fn overlapping_history_and_live_frames_are_consumed_once() {
        assert_eq!(unseen_bytes(4, 2, b"abcd"), Some(&b"cd"[..]));
        assert_eq!(unseen_bytes(9, 2, b"abcd"), Some(&b""[..]));
        assert_eq!(unseen_bytes(1, 2, b"abcd"), None);
    }
}
