use crate::agent::{
    AgentStore, AppEventEnvelope, AppEventPayload, AppSnapshot, DialogueMessage, TurnDelta,
    TurnPatch, APP_EVENT_NAME,
};
use crate::runtime::context::RuntimeContext;

use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct StateObservers {
    scoped: bool,
    scopes: HashMap<u64, Option<u64>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ObserveState {
    id: u64,
    session_id: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct ObservationId {
    id: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionSnapshotInput {
    session_id: u64,
}

pub(crate) fn scoped(app: &RuntimeContext) -> bool {
    app.observers.lock().is_ok_and(|observers| observers.scoped)
}

pub(crate) fn observe(app: &RuntimeContext, input: ObserveState) -> Result<Value, String> {
    let state = app
        .store
        .state
        .lock()
        .map_err(|_| "Workspace state is unavailable.")?;
    let mut observers = app
        .observers
        .lock()
        .map_err(|_| "State observers are unavailable.")?;
    if observers.scopes.len() >= 1024 || observers.scopes.contains_key(&input.id) {
        return Err("The state observation could not be registered.".into());
    }
    let snapshot = project_snapshot(app, &state, input.session_id)?;
    observers.scoped = true;
    observers.scopes.insert(input.id, input.session_id);
    Ok(snapshot)
}

pub(crate) fn unobserve(app: &RuntimeContext, input: ObservationId) -> Result<(), String> {
    app.observers
        .lock()
        .map_err(|_| "State observers are unavailable.")?
        .scopes
        .remove(&input.id);
    Ok(())
}

pub(crate) fn workspace_snapshot(store: &AgentStore) -> Result<AppSnapshot, String> {
    Ok(store
        .state
        .lock()
        .map_err(|_| "Workspace state is unavailable.")?
        .snapshot_for(false))
}

pub(crate) fn session_snapshot(
    app: &RuntimeContext,
    input: SessionSnapshotInput,
) -> Result<Value, String> {
    let state = app
        .store
        .state
        .lock()
        .map_err(|_| "Workspace state is unavailable.")?;
    project_snapshot(app, &state, Some(input.session_id))
}

fn project_snapshot(
    app: &RuntimeContext,
    state: &crate::state::AppState,
    session_id: Option<u64>,
) -> Result<Value, String> {
    match session_id {
        None => serde_json::to_value(state.snapshot_for(false)).map_err(|error| error.to_string()),
        Some(id) => {
            let session = state.session_view(id).ok_or("Session was not found.")?;
            Ok(json!({"revision": state.revision, "session": session,
                "harnessInteractions": app.store.harnesses.interactions(id)?,
            }))
        }
    }
}

pub(crate) fn emit_interaction(
    app: &RuntimeContext,
    event: crate::harness::HarnessInteractionEvent,
) {
    let Ok(observers) = app.observers.lock() else {
        return;
    };
    let scoped = observers.scoped;
    let observed = observers
        .scopes
        .values()
        .any(|scope| *scope == Some(event.session_id));
    drop(observers);
    if scoped {
        if observed {
            let _ = app.emit(
                daily_app_protocol::events::EVENT_SESSION_STATE,
                json!({"kind":"interactions_changed", "sessionId": event.session_id}),
            );
        }
    } else {
        let _ = app.emit(crate::harness::HARNESS_INTERACTION_EVENT_NAME, event);
    }
}

pub(crate) fn emit_snapshot(
    app: &RuntimeContext,
    snapshot: &AppSnapshot,
    changed_sessions: &[u64],
) -> Result<(), String> {
    let observers = app
        .observers
        .lock()
        .map_err(|_| "State observers are unavailable.")?;
    if !observers.scoped {
        drop(observers);
        return app.emit(
            APP_EVENT_NAME,
            AppEventEnvelope {
                payload: AppEventPayload::Snapshot {
                    snapshot: Box::new(snapshot.clone()),
                },
            },
        );
    }
    let workspace_observed = observers.scopes.values().any(Option::is_none);
    let sessions: Vec<_> = changed_sessions
        .iter()
        .copied()
        .filter(|id| observers.scopes.values().any(|scope| *scope == Some(*id)))
        .collect();
    drop(observers);
    if workspace_observed {
        // A request could have registered between constructing and publishing a legacy snapshot.
        let mut snapshot = snapshot.clone();
        snapshot.active_session = None;
        app.emit(daily_app_protocol::events::EVENT_WORKSPACE_STATE, snapshot)?;
    }
    for session_id in sessions {
        app.emit(
            daily_app_protocol::events::EVENT_SESSION_STATE,
            json!({
                "kind": "changed", "sessionId": session_id, "revision": snapshot.revision,
            }),
        )?;
    }
    Ok(())
}

pub(crate) fn emit_turn_delta(app: &RuntimeContext, delta: TurnDelta) -> Result<(), String> {
    let observers = app
        .observers
        .lock()
        .map_err(|_| "State observers are unavailable.")?;
    if !observers.scoped {
        drop(observers);
        return app.emit(
            APP_EVENT_NAME,
            AppEventEnvelope {
                payload: AppEventPayload::TurnDelta {
                    delta: Box::new(delta),
                },
            },
        );
    }
    let observed = observers
        .scopes
        .values()
        .any(|scope| *scope == Some(delta.session_id));
    let update_workspace =
        delta.turn_patch.status.is_some() && observers.scopes.values().any(Option::is_none);
    drop(observers);
    if update_workspace {
        app.emit(
            daily_app_protocol::events::EVENT_WORKSPACE_STATE,
            workspace_snapshot(&app.store)?,
        )?;
    }
    if observed {
        app.emit(
            daily_app_protocol::events::EVENT_SESSION_STATE,
            json!({"kind": "delta", "sessionId": delta.session_id, "delta": delta}),
        )?;
    }
    Ok(())
}

pub(crate) fn build_turn_delta(
    state: &crate::state::AppState,
    session_id: u64,
    turn_id: u64,
    turn_patch: TurnPatch,
    message_appends: Vec<DialogueMessage>,
) -> TurnDelta {
    TurnDelta {
        revision: state.revision,
        previous_session_revision: 0,
        session_id,
        turn_id,
        active_session_id: state.active_session_id,
        runtime: state.runtime_view(),
        session_updated_at: state.session(session_id).map(|session| session.updated_at),
        message_appends,
        turn_patch,
    }
}

pub(crate) fn mutate_state<F>(
    app: &RuntimeContext,
    store: &AgentStore,
    mutation: F,
) -> Result<AppSnapshot, String>
where
    F: FnOnce(&mut crate::state::AppState) -> Result<(), String>,
{
    let (snapshot, changed) = {
        let mut state = store
            .state
            .lock()
            .map_err(|_| "Application state is unavailable.".to_string())?;
        let previous = state.clone();
        if let Err(error) = mutation(&mut state).and_then(|()| state.persist(&store.project_root)) {
            *state = previous;
            return Err(error);
        }
        let old: HashMap<_, _> = previous
            .sessions
            .iter()
            .map(|session| (session.id, session))
            .collect();
        let mut changed: Vec<_> = state
            .sessions
            .iter()
            .filter(|session| {
                old.get(&session.id)
                    .is_none_or(|prior| !Arc::ptr_eq(prior, session))
            })
            .map(|session| session.id)
            .collect();
        changed.extend(
            previous
                .sessions
                .iter()
                .filter(|session| state.session(session.id).is_none())
                .map(|session| session.id),
        );
        (state.changed_snapshot(&changed, scoped(app)), changed)
    };
    emit_snapshot(app, &snapshot, &changed)?;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::DailyRuntime;
    use std::sync::Mutex;

    #[test]
    fn background_runtime_context_shares_scoped_observers() {
        let emitted = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = emitted.clone();
        let runtime = DailyRuntime::test_runtime();
        let store = runtime.handle.store.clone();
        let primary = RuntimeContext::new(
            store.clone(),
            Arc::new(move |event, _| {
                sink.lock().unwrap().push(event.to_string());
                Ok(())
            }),
        );
        observe(
            &primary,
            ObserveState {
                id: 1,
                session_id: None,
            },
        )
        .unwrap();

        let background = RuntimeContext::new(store.clone(), primary.emit_event.clone());
        assert!(scoped(&background));
        let snapshot = workspace_snapshot(&store).unwrap();
        emit_snapshot(&background, &snapshot, &[]).unwrap();

        let events = emitted.lock().unwrap();
        assert_eq!(events.as_slice(), &["workspace://state"]);
    }
}
