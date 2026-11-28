use daily_app_protocol::events::{
    ERR_FRAME_TOO_LARGE, ERR_INVALID_REQUEST, ERR_RESPONSE_TOO_LARGE, ERR_SERVER_BUSY,
    ERR_STARTUP_FAILED, ERR_UNSUPPORTED_PROTOCOL,
};
use daily_app_protocol::{
    read_protocol_frame, FrameRead, OutgoingFrame, ProtocolError, RequestFrame, MAX_FRAME_BYTES,
    PROTOCOL_VERSION,
};
use daily_desktop_runtime::{CoreResult, DailyRuntime, TerminalWorker, WorkspaceWriteLock};
use serde_json::{json, Value};
use std::fmt;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::BufReader;
use tokio::sync::Semaphore;

const MAX_CONCURRENT_REQUESTS: usize = 64;

#[derive(Debug)]
enum SendError {
    TooLarge(usize),
    Serialize(String),
    Io(String),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge(limit) => write!(f, "Protocol output frame exceeds {limit} bytes."),
            Self::Serialize(error) => write!(f, "Failed to serialize protocol frame: {error}"),
            Self::Io(error) => write!(f, "Failed to write protocol frame: {error}"),
        }
    }
}

#[derive(Clone)]
struct ProtocolWriter {
    stdout: Arc<Mutex<io::BufWriter<io::Stdout>>>,
}

impl ProtocolWriter {
    fn new() -> Self {
        Self {
            stdout: Arc::new(Mutex::new(io::BufWriter::new(io::stdout()))),
        }
    }

    fn send(&self, frame: &OutgoingFrame) -> Result<(), SendError> {
        let line = serde_json::to_vec(frame).map_err(|e| SendError::Serialize(e.to_string()))?;
        if line.len() > MAX_FRAME_BYTES {
            return Err(SendError::TooLarge(MAX_FRAME_BYTES));
        }
        let mut stdout = self
            .stdout
            .lock()
            .map_err(|_| SendError::Io("Protocol output is unavailable.".to_string()))?;
        stdout
            .write_all(&line)
            .and_then(|_| stdout.write_all(b"\n"))
            .and_then(|_| stdout.flush())
            .map_err(|error| SendError::Io(error.to_string()))
    }

    fn error(&self, id: Value, code: &str, message: impl Into<String>) {
        let _ = self.send(&OutgoingFrame::Response {
            id,
            ok: false,
            result: None,
            error: Some(ProtocolError {
                code: code.into(),
                message: message.into(),
            }),
        });
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.as_slice() == ["--claude-statusline"] {
        if let Err(error) = daily_desktop_runtime::write_claude_statusline() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(mcp_url) = mcp_stdio_url_from_args(&args) {
        let token = std::env::var("DAILY_MCP_TOKEN").unwrap_or_default();
        if let Err(error) = daily_desktop_runtime::run_mcp_stdio_bridge(&mcp_url, &token).await {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }

    let writer = ProtocolWriter::new();
    if let Err(error) = run(
        writer.clone(),
        args.iter().any(|arg| arg == "--terminal-worker"),
    )
    .await
    {
        let _ = writer.send(&OutgoingFrame::Fatal {
            error: ProtocolError {
                code: ERR_STARTUP_FAILED.into(),
                message: error.clone(),
            },
        });
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn mcp_stdio_url_from_args(args: &[String]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--mcp-stdio" {
            return iter
                .next()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
        }
    }
    None
}

#[derive(Clone)]
enum Service {
    Workspace(DailyRuntime),
    Terminal(TerminalWorker),
}

impl Service {
    async fn invoke(&self, method: String, params: Value) -> CoreResult<Value> {
        match self {
            Self::Workspace(runtime) => runtime.invoke(&method, params).await,
            Self::Terminal(worker) => {
                let worker = worker.clone();
                tokio::task::spawn_blocking(move || worker.invoke(&method, params))
                    .await
                    .map_err(|error| error.to_string())?
            }
        }
    }

    fn shutdown(&self) {
        match self {
            Self::Workspace(runtime) => runtime.shutdown(),
            Self::Terminal(worker) => worker.shutdown(),
        }
    }
}

async fn run(writer: ProtocolWriter, terminal: bool) -> Result<(), String> {
    let project_root = project_root_from_args(std::env::args().skip(1))?
        .canonicalize()
        .map_err(|error| format!("Failed to resolve workspace directory: {error}"))?;
    let _workspace_lock = if terminal {
        WorkspaceWriteLock::acquire_terminal(&project_root)?
    } else {
        WorkspaceWriteLock::acquire(&project_root)?
    };
    let event_writer = writer.clone();
    let emit = move |event: &str, payload| {
        event_writer
            .send(&OutgoingFrame::Event {
                event: event.to_string(),
                payload,
            })
            .map_err(|error| error.to_string())
    };
    let runtime = if terminal {
        Service::Terminal(TerminalWorker::new(project_root.clone(), emit))
    } else {
        Service::Workspace(DailyRuntime::new(project_root.clone(), emit)?)
    };

    writer
        .send(&OutgoingFrame::Ready {
            protocol_version: PROTOCOL_VERSION,
            workspace_root: project_root.display().to_string(),
        })
        .map_err(|error| error.to_string())?;

    let request_slots = Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS));
    let mut in_flight = tokio::task::JoinSet::new();
    let mut shut_down = false;
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut frame = Vec::new();
    loop {
        while in_flight.try_join_next().is_some() {}
        frame.clear();
        match read_protocol_frame(&mut reader, &mut frame, MAX_FRAME_BYTES)
            .await
            .map_err(|error| format!("Failed to read protocol input: {error}"))?
        {
            FrameRead::Eof => break,
            FrameRead::TooLarge => {
                writer.error(
                    Value::Null,
                    ERR_FRAME_TOO_LARGE,
                    format!("Protocol frame exceeds {MAX_FRAME_BYTES} bytes."),
                );
                continue;
            }
            FrameRead::Complete => {}
        }

        let request = match serde_json::from_slice::<RequestFrame>(&frame) {
            Ok(request) => request,
            Err(error) => {
                writer.error(Value::Null, ERR_INVALID_REQUEST, error.to_string());
                continue;
            }
        };
        if request.kind != "request" || request.protocol_version != PROTOCOL_VERSION {
            writer.error(
                request.id,
                ERR_UNSUPPORTED_PROTOCOL,
                format!("Daily app-server requires protocol version {PROTOCOL_VERSION}."),
            );
            continue;
        }
        if request.method == "shutdown" {
            in_flight.abort_all();
            runtime.shutdown();
            shut_down = true;
            writer
                .send(&OutgoingFrame::Response {
                    id: request.id,
                    ok: true,
                    result: Some(json!({ "shuttingDown": true })),
                    error: None,
                })
                .map_err(|error| error.to_string())?;
            break;
        }

        let Ok(permit) = request_slots.clone().try_acquire_owned() else {
            writer.error(
                request.id,
                ERR_SERVER_BUSY,
                format!("Daily app-server exceeded {MAX_CONCURRENT_REQUESTS} concurrent requests."),
            );
            continue;
        };
        let runtime = runtime.clone();
        let response_writer = writer.clone();
        let response_id = request.id.clone();
        in_flight.spawn(async move {
            let _permit = permit;
            let response = match runtime.invoke(request.method, request.params).await {
                Ok(result) => OutgoingFrame::Response {
                    id: request.id,
                    ok: true,
                    result: Some(result),
                    error: None,
                },
                Err(error) => OutgoingFrame::Response {
                    id: request.id,
                    ok: false,
                    result: None,
                    error: Some(ProtocolError {
                        code: error.code().into(),
                        message: error.into(),
                    }),
                },
            };
            if let Err(error) = response_writer.send(&response) {
                match error {
                    SendError::TooLarge(_) => {
                        response_writer.error(
                            response_id,
                            ERR_RESPONSE_TOO_LARGE,
                            error.to_string(),
                        );
                    }
                    SendError::Serialize(_) | SendError::Io(_) => eprintln!("{error}"),
                }
            }
        });
    }

    in_flight.abort_all();
    if !shut_down {
        runtime.shutdown();
    }
    Ok(())
}

fn project_root_from_args(args: impl Iterator<Item = String>) -> Result<PathBuf, String> {
    let mut args = args.peekable();
    while let Some(argument) = args.next() {
        if argument == "--project-root" {
            return args
                .next()
                .filter(|value| !value.trim().is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| "--project-root requires a directory path.".to_string());
        }
    }
    Err("Missing required --project-root argument.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_root_is_required() {
        assert!(project_root_from_args(std::iter::empty()).is_err());
        assert!(project_root_from_args(["--project-root".into()].into_iter()).is_err());
        assert_eq!(
            project_root_from_args(["--project-root".into(), "/tmp/example".into()].into_iter())
                .unwrap(),
            PathBuf::from("/tmp/example")
        );
    }

    #[tokio::test]
    async fn protocol_reader_discards_oversized_frame_and_recovers() {
        let input = b"123456789\nok\n";
        let mut reader = BufReader::with_capacity(3, &input[..]);
        let mut frame = Vec::new();

        assert_eq!(
            read_protocol_frame(&mut reader, &mut frame, 8)
                .await
                .unwrap(),
            FrameRead::TooLarge
        );
        assert!(frame.is_empty());
        assert_eq!(
            read_protocol_frame(&mut reader, &mut frame, 8)
                .await
                .unwrap(),
            FrameRead::Complete
        );
        assert_eq!(frame, b"ok\n");
    }

    #[tokio::test]
    async fn protocol_reader_accepts_final_frame_without_newline() {
        let input = b"request";
        let mut reader = BufReader::new(&input[..]);
        let mut frame = Vec::new();

        assert_eq!(
            read_protocol_frame(&mut reader, &mut frame, 8)
                .await
                .unwrap(),
            FrameRead::Complete
        );
        assert_eq!(frame, input);
        frame.clear();
        assert_eq!(
            read_protocol_frame(&mut reader, &mut frame, 8)
                .await
                .unwrap(),
            FrameRead::Eof
        );
    }
}
