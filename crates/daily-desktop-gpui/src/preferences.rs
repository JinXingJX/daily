use gpui::{point, px, size, App, Bounds, Global, WindowBounds};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};

const MAX_STATE_BYTES: u64 = 4 * 1024 * 1024;
const PREFERENCES_FILE: &str = "desktop-preferences.json";
const WINDOW_STATE: &str = "gpui-window-state.json";
const WINDOW_SAVE_DEBOUNCE: Duration = Duration::from_millis(350);

#[derive(Clone, Debug, PartialEq)]
pub struct Preferences {
    pub theme: String,
    pub sidebar_width: f32,
    pub sidebar_collapsed: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: "light".into(),
            sidebar_width: 212.,
            sidebar_collapsed: false,
        }
    }
}

#[derive(Deserialize, Serialize)]
struct PreferenceExport {
    version: u32,
    preferences: HashMap<String, String>,
}

impl Preferences {
    pub fn load() -> Self {
        Self::load_from(&data_dirs())
    }

    fn load_from(dirs: &[PathBuf]) -> Self {
        let stored = dirs
            .iter()
            .find_map(|dir| {
                read::<PreferenceExport>(&dir.join(PREFERENCES_FILE))
                    .filter(|export| export.version == 1)
            })
            .map(|export| export.preferences)
            .unwrap_or_default();
        Self {
            // Mineral Vellum (light architectural drafting studio) is the default primary polarity.
            theme: stored
                .get("daily:theme")
                .cloned()
                .unwrap_or_else(|| "light".into()),
            sidebar_width: stored
                .get("daily:sidebar-width")
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite() && *value > 0.)
                .map_or(212., |value| value.clamp(180., 320.)),
            sidebar_collapsed: stored
                .get("daily:sidebar-collapsed")
                .is_some_and(|value| value == "true"),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(root) = data_dirs().into_iter().next() else {
            return Ok(());
        };
        self.save_to(&root)
    }

    fn save_to(&self, root: &Path) -> Result<(), String> {
        let path = root.join(PREFERENCES_FILE);
        let mut stored = read::<PreferenceExport>(&path)
            .filter(|export| export.version == 1)
            .map(|export| export.preferences)
            .unwrap_or_default();
        stored.insert("daily:theme".into(), self.theme.clone());
        stored.insert(
            "daily:sidebar-width".into(),
            format!("{:.0}", self.sidebar_width.clamp(180., 320.)),
        );
        stored.insert(
            "daily:sidebar-collapsed".into(),
            if self.sidebar_collapsed {
                "true"
            } else {
                "false"
            }
            .into(),
        );
        let export = PreferenceExport {
            version: 1,
            preferences: stored,
        };
        atomic_write_json(root, &path, &export)
    }
}

enum SaveCommand {
    Window(PathBuf, WindowBounds),
    Preferences(Preferences),
    Flush(oneshot::Sender<()>),
}

/// App-global serialized actor coalescing window bounds and preference writes off the UI thread.
#[derive(Clone)]
pub struct WindowStateSaver {
    sender: mpsc::UnboundedSender<SaveCommand>,
}

impl Global for WindowStateSaver {}

impl WindowStateSaver {
    pub fn new(background: &Handle) -> Self {
        let (sender, mut receiver) = mpsc::unbounded_channel::<SaveCommand>();
        background.spawn(async move {
            let mut pending_windows: Vec<(PathBuf, WindowBounds)> = Vec::new();
            let mut pending_prefs: Option<Preferences> = None;

            fn record(
                cmd: SaveCommand,
                pending_windows: &mut Vec<(PathBuf, WindowBounds)>,
                pending_prefs: &mut Option<Preferences>,
                flushers: &mut Vec<oneshot::Sender<()>>,
            ) {
                match cmd {
                    SaveCommand::Window(workspace, bounds) => {
                        pending_windows.retain(|(path, _)| path != &workspace);
                        pending_windows.push((workspace, bounds));
                    }
                    SaveCommand::Preferences(prefs) => {
                        *pending_prefs = Some(prefs);
                    }
                    SaveCommand::Flush(tx) => flushers.push(tx),
                }
            }

            while let Some(first) = receiver.recv().await {
                let mut flushers = Vec::new();
                record(first, &mut pending_windows, &mut pending_prefs, &mut flushers);
                if flushers.is_empty() {
                    let deadline = tokio::time::Instant::now() + WINDOW_SAVE_DEBOUNCE;
                    loop {
                        tokio::select! {
                            next = receiver.recv() => match next {
                                Some(cmd) => {
                                    record(cmd, &mut pending_windows, &mut pending_prefs, &mut flushers);
                                    if !flushers.is_empty() {
                                        break;
                                    }
                                }
                                None => break,
                            },
                            _ = tokio::time::sleep_until(deadline) => break,
                        }
                    }
                }
                while let Ok(cmd) = receiver.try_recv() {
                    record(cmd, &mut pending_windows, &mut pending_prefs, &mut flushers);
                }
                let windows = std::mem::take(&mut pending_windows);
                let prefs = pending_prefs.take();
                if !windows.is_empty() || prefs.is_some() {
                    let result = tokio::task::spawn_blocking(move || {
                        if !windows.is_empty() {
                            if let Err(error) = remember_windows_batch(&windows) {
                                crate::log::warn(
                                    "preferences",
                                    "remember_windows_batch failed",
                                    error,
                                );
                            }
                        }
                        if let Some(prefs) = prefs {
                            if let Err(error) = prefs.save() {
                                crate::log::warn(
                                    "preferences",
                                    "failed to save desktop preferences",
                                    error,
                                );
                            }
                        }
                    })
                    .await;
                    if let Err(error) = result {
                        crate::log::warn("preferences", "persistence task failed", error);
                    }
                }
                for tx in flushers {
                    let _ = tx.send(());
                }
            }
        });
        Self { sender }
    }

    pub fn schedule(&self, workspace: PathBuf, bounds: WindowBounds) {
        let _ = self.sender.send(SaveCommand::Window(workspace, bounds));
    }

    pub fn schedule_preferences(&self, preferences: Preferences) {
        let _ = self.sender.send(SaveCommand::Preferences(preferences));
    }

    pub async fn flush(&self) {
        let (tx, rx) = oneshot::channel();
        if self.sender.send(SaveCommand::Flush(tx)).is_ok() {
            let _ = rx.await;
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SavedState {
    version: u32,
    last_active: Option<PathBuf>,
    windows: Vec<SavedWindow>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedWindow {
    #[serde(rename = "workspacePath")]
    pub workspace: PathBuf,
    bounds: SavedBounds,
    #[serde(default)]
    maximized: bool,
}

#[derive(Deserialize, Serialize)]
struct SavedBounds {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl SavedWindow {
    pub fn bounds(&self, cx: &App) -> Option<WindowBounds> {
        let SavedBounds {
            x,
            y,
            width,
            height,
        } = self.bounds;
        if !(320. ..=16_384.).contains(&width)
            || !(240. ..=16_384.).contains(&height)
            || !x.is_finite()
            || !y.is_finite()
        {
            return None;
        }
        let bounds = Bounds::new(point(px(x), px(y)), size(px(width), px(height)));
        let visible = cx.displays().iter().any(|display| {
            let display = display.bounds();
            bounds.right().min(display.right()) - bounds.left().max(display.left()) >= px(120.)
                && bounds.bottom().min(display.bottom()) - bounds.top().max(display.top())
                    >= px(80.)
        });
        visible.then_some(if self.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        })
    }
}

pub fn saved_windows() -> Vec<SavedWindow> {
    let Some(mut state) = load_window_state(&data_dirs()) else {
        return Vec::new();
    };
    state.windows.retain_mut(|window| {
        if !window.workspace.is_absolute() {
            return false;
        }
        let Ok(canonical) = window.workspace.canonicalize() else {
            return false;
        };
        window.workspace = canonical;
        window.workspace.is_dir()
    });
    if let Some(last) = state.last_active.and_then(|path| path.canonicalize().ok()) {
        state.windows.sort_by_key(|window| window.workspace == last);
    }
    state.windows.truncate(12);
    state.windows
}

fn load_window_state(data_dirs: &[PathBuf]) -> Option<SavedState> {
    // Fall back to the pre-GPUI file on the first launch of an existing installation.
    [WINDOW_STATE, "window-state.json"]
        .into_iter()
        .find_map(|name| {
            data_dirs.iter().find_map(|dir| {
                read::<SavedState>(&dir.join(name)).filter(|state| state.version == 1)
            })
        })
}

pub fn remember_windows_batch(updates: &[(PathBuf, WindowBounds)]) -> Result<(), String> {
    let Some(root) = data_dirs().into_iter().next() else {
        return Ok(());
    };
    remember_windows_batch_in(&root, updates)
}

fn remember_windows_batch_in(
    root: &Path,
    updates: &[(PathBuf, WindowBounds)],
) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    let path = root.join(WINDOW_STATE);
    let mut windows = load_window_state(&[root.to_path_buf()])
        .map(|state| state.windows)
        .unwrap_or_default();
    let mut last_active = None;
    for (workspace, bounds) in updates {
        let bounds_value = bounds.get_bounds();
        let record = SavedWindow {
            workspace: workspace.clone(),
            bounds: SavedBounds {
                x: bounds_value.origin.x.into(),
                y: bounds_value.origin.y.into(),
                width: bounds_value.size.width.into(),
                height: bounds_value.size.height.into(),
            },
            maximized: matches!(bounds, WindowBounds::Maximized(_)),
        };
        windows.retain(|saved| saved.workspace != *workspace);
        windows.push(record);
        last_active = Some(workspace.clone());
    }
    if windows.len() > 12 {
        windows.drain(..windows.len() - 12);
    }
    let state = SavedState {
        version: 1,
        last_active,
        windows,
    };
    atomic_write_json(root, &path, &state)
}

fn atomic_write_json<T: Serialize>(root: &Path, path: &Path, value: &T) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let temporary = tempfile::NamedTempFile::new_in(root).map_err(|error| error.to_string())?;
    serde_json::to_writer(temporary.as_file(), value).map_err(|error| error.to_string())?;
    temporary.persist(path).map_err(|error| error.to_string())?;
    Ok(())
}

fn data_dirs() -> Vec<PathBuf> {
    if let Some(path) = std::env::var_os("DAILY_DESKTOP_STATE_DIR") {
        return vec![PathBuf::from(path)];
    }
    let common = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    };
    common
        .into_iter()
        .flat_map(|root| [root.join("Daily"), root.join("daily")])
        .collect()
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_window_state_takes_precedence_over_the_migration_file() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = [temp.path().to_owned()];
        let write = |name, workspace: &str| {
            let state = serde_json::json!({
                "version": 1,
                "lastActive": workspace,
                "windows": [],
            });
            std::fs::write(temp.path().join(name), state.to_string()).unwrap();
        };
        write("window-state.json", "legacy");
        assert_eq!(
            load_window_state(&dirs).unwrap().last_active,
            Some("legacy".into())
        );
        write(WINDOW_STATE, "native");
        assert_eq!(
            load_window_state(&dirs).unwrap().last_active,
            Some("native".into())
        );
    }

    #[test]
    fn preferences_round_trip_and_preserve_unknown_keys() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join(PREFERENCES_FILE),
            serde_json::json!({
                "version": 1,
                "preferences": {
                    "daily:theme": "light",
                    "custom:keep": "preserved"
                }
            })
            .to_string(),
        )
        .unwrap();

        let prefs = Preferences {
            theme: "dark".into(),
            sidebar_width: 264.,
            sidebar_collapsed: true,
        };
        prefs.save_to(temp.path()).unwrap();

        let reloaded = Preferences::load_from(&[temp.path().to_owned()]);
        assert_eq!(reloaded, prefs);

        let raw: PreferenceExport = read(&temp.path().join(PREFERENCES_FILE)).unwrap();
        assert_eq!(
            raw.preferences.get("custom:keep").map(String::as_str),
            Some("preserved")
        );
    }

    #[test]
    fn batch_window_save_preserves_multiple_workspaces_without_clobbering() {
        let temp = tempfile::tempdir().unwrap();
        let ws_a = temp.path().join("alpha");
        let ws_b = temp.path().join("beta");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        let b1 = WindowBounds::Windowed(Bounds::new(
            point(px(10.), px(20.)),
            size(px(800.), px(600.)),
        ));
        let b2 = WindowBounds::Windowed(Bounds::new(
            point(px(50.), px(60.)),
            size(px(900.), px(700.)),
        ));
        remember_windows_batch_in(temp.path(), &[(ws_a.clone(), b1), (ws_b.clone(), b2)]).unwrap();
        let state = load_window_state(&[temp.path().to_owned()]).unwrap();
        assert_eq!(state.windows.len(), 2);
        assert_eq!(state.last_active.as_ref(), Some(&ws_b));
    }
}
