use daily_app_protocol::events::{
    EVENT_SESSION_STATE, EVENT_TERMINAL_OUTPUT, EVENT_WORKSPACE_STATE,
};
use daily_app_protocol::{
    read_protocol_frame, FrameRead, OutgoingFrame, RequestFrame, MAX_FRAME_BYTES, PROTOCOL_VERSION,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{ChildStdout, Command};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Semaphore};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PENDING: usize = 64;

#[derive(Clone, Debug)]
pub struct SidecarError {
    pub code: Option<String>,
    pub message: String,
}

impl SidecarError {
    fn transport(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
        }
    }
}

impl fmt::Display for SidecarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code.as_deref() {
            Some(code) if !code.is_empty() && code != "command_failed" => {
                write!(f, "[{code}] {}", self.message)
            }
            _ => f.write_str(&self.message),
        }
    }
}

#[derive(Debug)]
pub struct Event {
    pub name: String,
    pub payload: Value,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Scope {
    Workspace,
    Session(u64),
    Terminal(String),
}

type StateChannels = Mutex<HashMap<Scope, broadcast::Sender<Arc<Value>>>>;
type Pending = Mutex<HashMap<u64, oneshot::Sender<Result<Value, SidecarError>>>>;

#[derive(Clone)]
pub struct Sidecar {
    shared: Arc<Connection>,
}

struct Connection {
    writer: mpsc::Sender<Vec<u8>>,
    next_id: AtomicU64,
    pending: Arc<Pending>,
    capacity: Semaphore,
    events: broadcast::Sender<Arc<Event>>,
    state_events: Arc<StateChannels>,
    failure: watch::Receiver<Option<String>>,
}

impl Sidecar {
    async fn start(
        executable: PathBuf,
        workspace: PathBuf,
        terminal: bool,
    ) -> Result<Self, String> {
        let workspace = workspace
            .canonicalize()
            .map_err(|error| format!("Could not resolve workspace: {error}"))?;
        let mut command = Command::new(executable);
        if terminal {
            command.arg("--terminal-worker");
        }
        command
            .arg("--project-root")
            .arg(&workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW

        let mut child = command
            .spawn()
            .map_err(|error| format!("Could not start Daily backend: {error}"))?;
        let mut stdin = child.stdin.take().ok_or("Missing backend input pipe")?;
        let mut reader = BufReader::new(child.stdout.take().ok_or("Missing backend output pipe")?);
        let mut buffer = Vec::new();
        let ready = tokio::time::timeout(STARTUP_TIMEOUT, next_frame(&mut reader, &mut buffer))
            .await
            .map_err(|_| "Daily backend startup timed out")??;
        match ready {
            OutgoingFrame::Ready {
                protocol_version: PROTOCOL_VERSION,
                workspace_root,
            } if Path::new(&workspace_root).canonicalize().ok().as_ref() == Some(&workspace) => {}
            OutgoingFrame::Fatal { error } => return Err(error.message),
            _ => return Err("Daily backend started with a different workspace or protocol".into()),
        }

        let pending = Arc::new(Pending::default());
        let (writer, mut requests) = mpsc::channel::<Vec<u8>>(MAX_PENDING);
        tokio::spawn(async move {
            while let Some(frame) = requests.recv().await {
                if stdin.write_all(&frame).await.is_err() {
                    break;
                }
            }
            let _ = stdin.shutdown().await;
        });
        let (events, _) = broadcast::channel(256);
        let state_events = Arc::new(StateChannels::default());
        let scoped_events = state_events.clone();
        let (failure_sender, failure) = watch::channel(None);
        let response_pending = pending.clone();
        let response_events = events.clone();

        tokio::spawn(async move {
            let reason = loop {
                match next_frame(&mut reader, &mut buffer).await {
                    Ok(OutgoingFrame::Response {
                        id,
                        ok,
                        result,
                        error,
                    }) => {
                        if let Some(reply) = id
                            .as_u64()
                            .and_then(|id| response_pending.lock().ok()?.remove(&id))
                        {
                            let response = if ok {
                                Ok(result.unwrap_or(Value::Null))
                            } else {
                                Err(error.map_or_else(
                                    || {
                                        SidecarError::transport(
                                            "Daily backend rejected the request",
                                        )
                                    },
                                    |error| SidecarError {
                                        code: Some(error.code),
                                        message: error.message,
                                    },
                                ))
                            };
                            let _ = reply.send(response);
                        }
                    }
                    Ok(OutgoingFrame::Event { event, payload })
                        if matches!(
                            event.as_str(),
                            EVENT_WORKSPACE_STATE | EVENT_SESSION_STATE | EVENT_TERMINAL_OUTPUT
                        ) =>
                    {
                        let scope = match event.as_str() {
                            EVENT_WORKSPACE_STATE => Some(Scope::Workspace),
                            EVENT_SESSION_STATE => {
                                payload["sessionId"].as_u64().map(Scope::Session)
                            }
                            _ => payload["id"]
                                .as_str()
                                .map(|id| Scope::Terminal(id.to_owned())),
                        };
                        if let (Some(scope), Ok(mut channels)) = (scope, scoped_events.lock()) {
                            if channels
                                .get(&scope)
                                .is_some_and(|channel| channel.send(Arc::new(payload)).is_err())
                            {
                                channels.remove(&scope);
                            }
                        }
                    }
                    Ok(OutgoingFrame::Event { event, payload }) => {
                        let _ = response_events.send(Arc::new(Event {
                            name: event,
                            payload,
                        }));
                    }
                    Ok(OutgoingFrame::Fatal { error }) => break error.message,
                    Ok(OutgoingFrame::Ready { .. }) => break "Unexpected backend handshake".into(),
                    Err(error) => break error,
                }
            };
            let _ = child.kill().await;
            failure_sender.send_replace(Some(reason.clone()));
            if let Ok(mut pending) = response_pending.lock() {
                for (_, reply) in pending.drain() {
                    let _ = reply.send(Err(SidecarError::transport(reason.clone())));
                }
            }
        });

        Ok(Self {
            shared: Arc::new(Connection {
                writer,
                next_id: AtomicU64::new(1),
                pending,
                capacity: Semaphore::new(MAX_PENDING),
                events,
                state_events,
                failure,
            }),
        })
    }

    fn healthy(&self) -> bool {
        self.shared.failure.borrow().is_none()
    }

    pub async fn observe_state<T: DeserializeOwned>(
        &self,
        session_id: Option<u64>,
    ) -> Result<(StateObservation, T), String> {
        let scope = session_id.map_or(Scope::Workspace, Scope::Session);
        let observation = self.open_observation(scope)?;
        let id = observation.id;
        let snapshot = self
            .call(
                "observe_state",
                json!({"input":{"id":id,"sessionId":session_id}}),
            )
            .await?;
        Ok((observation, snapshot))
    }

    pub async fn observe_terminal<T: DeserializeOwned>(
        &self,
        terminal_id: String,
    ) -> Result<(StateObservation, T), String> {
        let observation = self.open_observation(Scope::Terminal(terminal_id.clone()))?;
        let id = observation.id;
        let history = self
            .call(
                "terminal_observe",
                json!({"input":{"id":id,"terminalId":terminal_id}}),
            )
            .await?;
        Ok((observation, history))
    }

    fn open_observation(&self, scope: Scope) -> Result<StateObservation, String> {
        let events = self
            .shared
            .state_events
            .lock()
            .map_err(|e| e.to_string())?
            .entry(scope.clone())
            .or_insert_with(|| broadcast::channel(128).0)
            .subscribe();
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        Ok(StateObservation {
            id,
            scope,
            client: self.clone(),
            events,
            background: tokio::runtime::Handle::current(),
        })
    }

    pub fn events(&self) -> broadcast::Receiver<Arc<Event>> {
        self.shared.events.subscribe()
    }

    pub fn failure(&self) -> watch::Receiver<Option<String>> {
        self.shared.failure.clone()
    }

    pub async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<T, String> {
        self.call_typed(method, params)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn call_typed<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<T, SidecarError> {
        let response = tokio::time::timeout(COMMAND_TIMEOUT, self.request(method, params))
            .await
            .map_err(|_| {
                SidecarError::transport(format!("Daily backend command {method} timed out"))
            })??;
        serde_json::from_value(response)
            .map_err(|error| SidecarError::transport(format!("Invalid {method} response: {error}")))
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, SidecarError> {
        let _permit = self
            .shared
            .capacity
            .acquire()
            .await
            .map_err(|e| SidecarError::transport(e.to_string()))?;
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let mut frame = serde_json::to_vec(&RequestFrame {
            kind: "request".into(),
            protocol_version: PROTOCOL_VERSION,
            id: Value::from(id),
            method: method.into(),
            params,
        })
        .map_err(|error| SidecarError::transport(error.to_string()))?;
        frame.push(b'\n');
        if frame.len() > MAX_FRAME_BYTES {
            return Err(SidecarError::transport(
                "Daily backend request exceeds the frame limit",
            ));
        }

        let (reply, response) = oneshot::channel();
        let registration = RequestRegistration {
            pending: &self.shared.pending,
            id,
        };
        {
            let mut pending = registration
                .pending
                .lock()
                .map_err(|e| SidecarError::transport(e.to_string()))?;
            if let Some(failure) = self.shared.failure.borrow().as_ref() {
                return Err(SidecarError::transport(failure.clone()));
            }
            pending.insert(id, reply);
        }
        self.shared
            .writer
            .send(frame)
            .await
            .map_err(|_| SidecarError::transport("Daily backend input is closed"))?;
        response
            .await
            .map_err(|_| SidecarError::transport("Daily backend stopped before responding"))?
    }
}

pub struct StateObservation {
    id: u64,
    scope: Scope,
    client: Sidecar,
    background: tokio::runtime::Handle,
    pub events: broadcast::Receiver<Arc<Value>>,
}

impl Drop for StateObservation {
    fn drop(&mut self) {
        if let Ok(mut channels) = self.client.shared.state_events.lock() {
            if channels
                .get(&self.scope)
                .is_some_and(|channel| channel.receiver_count() <= 1)
            {
                channels.remove(&self.scope);
            }
        }
        let id = self.id;
        let client = self.client.clone();
        let method = match self.scope {
            Scope::Terminal(_) => "terminal_unobserve",
            _ => "unobserve_state",
        };
        self.background.spawn(async move {
            let _ = client
                .call::<Value>(method, json!({"input":{"id":id}}))
                .await;
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkspaceProcess {
    Agent,
    Terminal,
}

type WorkspaceWorkers =
    HashMap<(PathBuf, WorkspaceProcess), Arc<tokio::sync::Mutex<Option<Sidecar>>>>;

#[derive(Clone, Default)]
pub struct WorkspaceRuntimes(Arc<Mutex<WorkspaceWorkers>>);

impl gpui::Global for WorkspaceRuntimes {}

impl WorkspaceRuntimes {
    pub async fn shutdown(self) {
        let workers: Vec<_> = self.0.lock().map_or_else(
            |_| Vec::new(),
            |registry| registry.values().cloned().collect(),
        );
        let mut shutdowns = tokio::task::JoinSet::new();
        for worker in workers {
            shutdowns.spawn(async move {
                let worker = worker.lock().await.take();
                if let Some(client) = worker {
                    let _ = client.call::<Value>("shutdown", json!({})).await;
                }
            });
        }
        while shutdowns.join_next().await.is_some() {}
    }

    pub async fn connect(
        &self,
        root: PathBuf,
        process: WorkspaceProcess,
    ) -> Result<Sidecar, String> {
        let root = root
            .canonicalize()
            .map_err(|e| format!("Could not resolve workspace: {e}"))?;
        let slot = self
            .0
            .lock()
            .map_err(|e| e.to_string())?
            .entry((root.clone(), process))
            .or_default()
            .clone();
        let mut worker = slot.lock().await;
        if let Some(client) = worker.as_ref().filter(|client| client.healthy()) {
            return Ok(client.clone());
        }
        let client =
            Sidecar::start(executable()?, root, process == WorkspaceProcess::Terminal).await?;
        *worker = Some(client.clone());
        Ok(client)
    }
}

struct RequestRegistration<'a> {
    pending: &'a Pending,
    id: u64,
}

impl Drop for RequestRegistration<'_> {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&self.id);
        }
    }
}

async fn next_frame(
    reader: &mut BufReader<ChildStdout>,
    buffer: &mut Vec<u8>,
) -> Result<OutgoingFrame, String> {
    buffer.clear();
    match read_protocol_frame(reader, buffer, MAX_FRAME_BYTES)
        .await
        .map_err(|e| e.to_string())?
    {
        FrameRead::Complete => {
            serde_json::from_slice(buffer).map_err(|e| format!("Invalid backend frame: {e}"))
        }
        FrameRead::TooLarge => Err("Daily backend response exceeds the frame limit".into()),
        FrameRead::Eof => Err("Daily backend disconnected".into()),
    }
}

pub fn executable() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("DAILY_APP_SERVER") {
        return Ok(path.into());
    }
    let name = format!("daily-app-server{}", std::env::consts::EXE_SUFFIX);
    let current = std::env::current_exe().map_err(|error| error.to_string())?;
    let sidecar = current.with_file_name(name);
    if sidecar.is_file() {
        return Ok(sidecar);
    }
    Err("Daily backend executable is missing. Run `npm run dev` from the source checkout.".into())
}
