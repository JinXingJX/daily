pub mod boards;
pub mod events;
pub mod project;
pub mod terminal;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

pub const PROTOCOL_VERSION: u32 = 3;
pub const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Eq, PartialEq)]
pub enum FrameRead {
    Complete,
    TooLarge,
    Eof,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestFrame {
    pub kind: String,
    pub protocol_version: u32,
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OutgoingFrame {
    #[serde(rename_all = "camelCase")]
    Ready {
        protocol_version: u32,
        workspace_root: String,
    },
    Response {
        id: Value,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<ProtocolError>,
    },
    Event {
        event: String,
        payload: Value,
    },
    Fatal {
        error: ProtocolError,
    },
}

pub async fn read_protocol_frame<R>(
    reader: &mut R,
    frame: &mut Vec<u8>,
    limit: usize,
) -> io::Result<FrameRead>
where
    R: AsyncBufRead + Unpin,
{
    let mut too_large = false;
    loop {
        let buffer = reader.fill_buf().await?;
        if buffer.is_empty() {
            return Ok(if too_large {
                FrameRead::TooLarge
            } else if frame.is_empty() {
                FrameRead::Eof
            } else {
                FrameRead::Complete
            });
        }

        let newline = buffer.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(buffer.len(), |index| index + 1);
        if !too_large {
            if frame.len().saturating_add(consumed) > limit {
                too_large = true;
                frame.clear();
            } else {
                frame.extend_from_slice(&buffer[..consumed]);
            }
        }
        reader.consume(consumed);

        if newline.is_some() {
            return Ok(if too_large {
                FrameRead::TooLarge
            } else {
                FrameRead::Complete
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::boards::{default_seeded_board, BoardDocument, NodeSovereignty, HUMAN_AVOID_RADIUS};
    use super::terminal::{
        SavedTerminal, TerminalOutputEvent, TerminalProgram, TerminalSessionView, TerminalStatus,
    };
    use serde_json::json;

    #[test]
    fn board_document_round_trips_and_repels_human_cursor() {
        let mut board = default_seeded_board(1, 0);
        let json = serde_json::to_string(&board).expect("serialize board");
        let decoded: BoardDocument = serde_json::from_str(&json).expect("deserialize board");
        assert_eq!(decoded.id, board.id);
        assert_eq!(decoded.nodes.len(), board.nodes.len());

        let (x, y) = board.find_safe_slot((100.0, 100.0), (320.0, 220.0), Some((200.0, 200.0)));
        let cx = x + 160.0;
        let cy = y + 110.0;
        let dist = ((cx - 200.0).powi(2) + (cy - 200.0).powi(2)).sqrt();
        assert!(
            dist >= HUMAN_AVOID_RADIUS,
            "slot too close to human cursor: {dist}"
        );

        let first_id = board.nodes[0].id.clone();
        board.toggle_lock(&first_id);
        assert_eq!(board.nodes[0].sovereignty, NodeSovereignty::HumanLocked);
        assert!(!board.remove_node("agent-core-main"));
        let prev_x = board.nodes[0].x;
        assert!(board.move_node(&first_id, 6.0, 0.0));
        assert_eq!(board.nodes[0].x, ((prev_x + 6.0) / 4.0).round() * 4.0);
    }

    #[test]
    fn terminal_wire_types_deserialize_legacy_and_current_payloads() {
        let session: TerminalSessionView = serde_json::from_value(json!({
            "id": "term-1",
            "title": "Codex",
            "cwd": "/tmp",
            "shell": "codex",
            "status": "running",
            "cols": 100,
            "rows": 30,
            "createdAt": 1234,
            "program": "codex",
        }))
        .expect("deserialize TerminalSessionView");
        assert_eq!(session.status, TerminalStatus::Running);
        assert_eq!(session.program, TerminalProgram::Codex);
        assert_eq!(session.program.as_str(), "codex");

        let saved: SavedTerminal = serde_json::from_value(json!({
            "sessionId": "abc",
            "projectId": "proj-1",
            "cwd": "/tmp",
            "title": "Resume",
            "program": "claude",
        }))
        .expect("deserialize SavedTerminal");
        assert_eq!(saved.program, TerminalProgram::Claude);

        let output: TerminalOutputEvent = serde_json::from_value(json!({
            "id": "term-1",
            "dataBase64": "aGVsbG8=",
            "startOffset": 10,
        }))
        .expect("deserialize TerminalOutputEvent");
        assert_eq!(output.end_offset(), 15);
    }
}
