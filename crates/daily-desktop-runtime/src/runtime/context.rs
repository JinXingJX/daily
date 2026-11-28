use super::events::StateObservers;
use crate::agent::AgentStore;
use serde::Serialize;
use serde_json::Value;
use std::sync::{Arc, Mutex};

pub(crate) type EventCallback = dyn Fn(&str, Value) -> Result<(), String> + Send + Sync;

#[derive(Clone)]
pub struct RuntimeContext {
    pub(crate) store: Arc<AgentStore>,
    pub(crate) emit_event: Arc<EventCallback>,
    pub(crate) observers: Arc<Mutex<StateObservers>>,
    pub(crate) worktree_operations: Arc<Mutex<()>>,
}

impl RuntimeContext {
    pub(crate) fn new(store: Arc<AgentStore>, emit_event: Arc<EventCallback>) -> Self {
        let observers = store.observers.clone();
        let worktree_operations = store.worktree_operations.clone();
        Self {
            store,
            emit_event,
            observers,
            worktree_operations,
        }
    }

    pub(crate) fn emit<T: Serialize>(&self, event: &str, payload: T) -> Result<(), String> {
        let payload = serde_json::to_value(payload)
            .map_err(|error| format!("Failed to serialize {event}: {error}"))?;
        (self.emit_event)(event, payload)
    }

    pub(crate) fn state(&self) -> Arc<AgentStore> {
        self.store.clone()
    }
}
