use crate::fs_utils::sandbox::resolve_sandboxed_path;
use crate::runtime::{context::EventCallback, parse_input};
use crate::state::persistence::WorkspaceFile;
use crate::terminal::TerminalManager;
use crate::{terminal_sessions, CoreError, CoreResult};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Owns PTYs without constructing an agent runtime or acquiring its workspace lock.
#[derive(Clone)]
pub struct TerminalWorker {
    root: Arc<PathBuf>,
    terminals: Arc<TerminalManager>,
    emit: Arc<EventCallback>,
    observers: Arc<Mutex<HashMap<u64, String>>>,
}

impl TerminalWorker {
    pub fn new<F>(root: PathBuf, emit: F) -> Self
    where
        F: Fn(&str, Value) -> Result<(), String> + Send + Sync + 'static,
    {
        let observers = Arc::new(Mutex::new(HashMap::<u64, String>::new()));
        let demand = observers.clone();
        Self {
            root: Arc::new(root),
            terminals: Arc::default(),
            observers,
            emit: Arc::new(move |event, payload| {
                if event == "terminal://output" {
                    let observed = demand.lock().is_ok_and(|observers| {
                        observers
                            .values()
                            .any(|id| payload["id"].as_str() == Some(id))
                    });
                    if !observed {
                        return Ok(());
                    }
                }
                emit(event, payload)
            }),
        }
    }

    pub fn shutdown(&self) {
        self.terminals.close_all();
    }

    pub fn invoke(&self, method: &str, params: Value) -> CoreResult<Value> {
        let result = match method {
            "terminal_list" => serde_json::to_value(self.terminals.list()?),
            "terminal_create" => serde_json::to_value(self.terminals.create_for_workspace(
                &self.root,
                |id| project_path(&self.root, id),
                self.emit.clone(),
                parse_input(&params)?,
            )?),
            "terminal_write" => return Ok(self.terminals.write(parse_input(&params)?)?),
            "terminal_resize" => return Ok(self.terminals.resize(parse_input(&params)?)?),
            "terminal_observe" => serde_json::to_value(self.observe(parse_input(&params)?)?),
            "terminal_unobserve" => {
                let input: TerminalObservationId = parse_input(&params)?;
                self.observers
                    .lock()
                    .map_err(|_| "Terminal observers are unavailable.")?
                    .remove(&input.id);
                return Ok(Value::Null);
            }
            "terminal_history" => {
                serde_json::to_value(self.terminals.history(parse_input(&params)?)?)
            }
            "terminal_close" => {
                return Ok(self
                    .terminals
                    .close_with(&*self.emit, parse_input(&params)?)?)
            }
            "terminal_saved_sessions" => serde_json::to_value(terminal_sessions::load(&self.root)?),
            "terminal_claude_quota" => serde_json::to_value(
                self.terminals
                    .claude_quota(&self.root, parse_input(&params)?)?,
            ),
            _ => return Err(CoreError::UnknownCommand(method.to_owned())),
        };
        result.map_err(|error| CoreError::from(error.to_string()))
    }

    fn observe(&self, input: ObserveTerminal) -> CoreResult<crate::terminal::TerminalHistoryView> {
        let mut observers = self
            .observers
            .lock()
            .map_err(|_| "Terminal observers are unavailable.")?;
        if observers.len() >= 1024 || observers.contains_key(&input.id) {
            return Err("This terminal observation could not be registered.".into());
        }
        // Output is committed to scrollback before checking this table. Live output
        // around attachment is therefore either in history, streamed, or both.
        let history = self.terminals.history(crate::terminal::TerminalIdInput {
            id: input.terminal_id.clone(),
        })?;
        observers.insert(input.id, input.terminal_id);
        Ok(history)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ObserveTerminal {
    id: u64,
    terminal_id: String,
}

#[derive(Deserialize)]
struct TerminalObservationId {
    id: u64,
}

fn project_path(root: &Path, project_id: &str) -> Result<String, String> {
    let path = resolve_sandboxed_path(root, ".daily/workspace.json")?;
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    if file.metadata().map_err(|error| error.to_string())?.len()
        > crate::state::MAX_STATE_FILE_BYTES as u64
    {
        return Err("Workspace state is too large.".into());
    }
    let workspace: WorkspaceFile = serde_json::from_reader(std::io::BufReader::new(file))
        .map_err(|error| error.to_string())?;
    workspace
        .projects
        .into_iter()
        .find(|project| project.id == project_id)
        .map(|project| project.path)
        .ok_or_else(|| "Select a registered project before starting an agent terminal.".into())
}
