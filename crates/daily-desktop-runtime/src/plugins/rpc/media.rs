//! Host-owned references to local media. Importing registers a path, never copies its bytes.
use crate::agent::AgentStore;
use crate::fs_utils::sandbox::{
    read_limited_text, resolve_plugin_file_path, resolve_workspace_file_path,
};
use crate::fs_utils::{atomic_write, copy_file_atomically};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const REGISTRY: &str = "media-references.json";
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reference {
    id: String,
    name: String,
    path: String,
    plugin_file: bool,
    bytes: u64,
    modified_at: u64,
    mime: String,
}

pub(crate) fn ensure_enabled(state: &AgentStore, plugin_id: &str) -> Result<(), String> {
    let state = state
        .state
        .lock()
        .map_err(|_| "Application state is unavailable.")?;
    if !state.plugins.manifest_for(plugin_id)?.enabled {
        return Err("Plugin is disabled.".into());
    }
    Ok(())
}

fn registry(root: &Path, plugin: &str) -> Result<Vec<Reference>, String> {
    let path = resolve_plugin_file_path(root, plugin, REGISTRY)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&read_limited_text(
        &path,
        16 * 1024 * 1024,
        "media registry",
    )?)
    .map_err(|e| format!("Cannot read media registry: {e}"))
}

fn save(root: &Path, plugin: &str, refs: &[Reference]) -> Result<(), String> {
    atomic_write(
        &resolve_plugin_file_path(root, plugin, REGISTRY)?,
        serde_json::to_vec(refs).map_err(|e| e.to_string())?,
    )
}

pub(crate) fn mime(path: &Path) -> Option<&'static str> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "mp4" | "m4v" => "video/mp4",
            "mov" => "video/quicktime",
            "webm" => "video/webm",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "wav" => "audio/wav",
            "mp3" => "audio/mpeg",
            "m4a" => "audio/mp4",
            "ogg" => "audio/ogg",
            "md" | "txt" | "srt" | "vtt" | "csv" => "text/plain",
            "json" => "application/json",
            _ => return None,
        },
    )
}

fn source(root: &Path, plugin: &str, item: &Reference) -> Result<PathBuf, String> {
    let path = if item.plugin_file {
        resolve_plugin_file_path(root, plugin, &item.path)?
    } else {
        PathBuf::from(&item.path)
    };
    let canonical = path
        .canonicalize()
        .map_err(|_| "Media is offline. Relink its source file.".to_string())?;
    if !item.plugin_file && canonical != path {
        return Err("Media source changed. Relink its source file.".into());
    }
    if !canonical.is_file() {
        return Err("Media source must be a regular file.".into());
    }
    Ok(canonical)
}

fn view(root: &Path, plugin: &str, item: &Reference) -> Value {
    let metadata =
        source(root, plugin, item).and_then(|p| fs::metadata(p).map_err(|e| e.to_string()));
    let changed = metadata
        .as_ref()
        .is_ok_and(|m| m.len() != item.bytes || modified(m) != item.modified_at);
    let mut value = serde_json::to_value(item).unwrap();
    if item.plugin_file {
        if let Ok(path) = resolve_plugin_file_path(root, plugin, &item.path) {
            value["path"] = json!(path);
        }
    }
    value["available"] = json!(metadata.is_ok());
    value["changed"] = json!(changed);
    value
}

fn modified(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// External paths originate in the desktop file picker or a validated workspace path.
pub(crate) fn register(
    root: &Path,
    plugin: &str,
    path: &str,
    plugin_file: bool,
    replace_id: Option<&str>,
) -> Result<Value, String> {
    let input = if plugin_file {
        resolve_plugin_file_path(root, plugin, path)?
    } else {
        let p = PathBuf::from(path);
        if !p.is_absolute() {
            return Err("Media source must be an absolute path.".into());
        }
        p
    };
    let canonical = input
        .canonicalize()
        .map_err(|e| format!("Cannot resolve media: {e}"))?;
    let metadata = fs::metadata(&canonical).map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Media source must be a regular file.".into());
    }
    let mime = mime(&canonical).ok_or("Unsupported media file type.")?;
    let stored_path = if plugin_file {
        path.to_string()
    } else {
        canonical.to_string_lossy().into_owned()
    };
    let mut refs = registry(root, plugin)?;
    if replace_id.is_none() {
        if let Some(existing) = refs.iter().find(|r| {
            r.path == stored_path
                && r.plugin_file == plugin_file
                && r.bytes == metadata.len()
                && r.modified_at == modified(&metadata)
        }) {
            return Ok(view(root, plugin, existing));
        }
    }
    if refs.len() >= 10_000 && replace_id.is_none() {
        return Err("Media registry supports at most 10000 files.".into());
    }
    if let Some(id) = replace_id {
        if !refs.iter().any(|r| r.id == id) {
            return Err("Media reference was not found.".into());
        }
    }
    let item = Reference {
        id: replace_id.map(str::to_owned).unwrap_or_else(|| {
            format!(
                "media-{}-{}-{}",
                std::process::id(),
                crate::util::unique_stamp(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            )
        }),
        name: canonical
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        path: stored_path,
        plugin_file,
        bytes: metadata.len(),
        modified_at: modified(&metadata),
        mime: mime.into(),
    };
    refs.retain(|r| r.id != item.id);
    refs.push(item.clone());
    save(root, plugin, &refs)?;
    Ok(view(root, plugin, &item))
}

pub(crate) fn source_for_id(root: &Path, plugin: &str, id: &str) -> Result<Value, String> {
    let refs = registry(root, plugin)?;
    let item = refs
        .iter()
        .find(|r| r.id == id)
        .ok_or("Media reference was not found.")?;
    Ok(json!({ "path": source(root, plugin, item)?, "mime": item.mime }))
}

pub(crate) fn dispatch(
    root: &Path,
    plugin: &str,
    method: &str,
    payload: Value,
) -> Result<Value, String> {
    let id = payload.get("id").and_then(Value::as_str).unwrap_or("");
    match method {
        "media.list" => Ok(
            json!({"items": registry(root, plugin)?.iter().map(|r| view(root, plugin, r)).collect::<Vec<_>>()}),
        ),
        "media.get" => registry(root, plugin)?
            .iter()
            .find(|r| r.id == id)
            .map(|r| view(root, plugin, r))
            .ok_or("Media reference was not found.".into()),
        "media.registerPluginFile" => register(
            root,
            plugin,
            payload["path"].as_str().ok_or("Media path is required.")?,
            true,
            None,
        ),
        "media.registerWorkspaceFile" => {
            let path = resolve_workspace_file_path(
                root,
                payload["path"].as_str().ok_or("Media path is required.")?,
            )?;
            register(
                root,
                plugin,
                path.to_str().ok_or("Media path is not valid UTF-8.")?,
                false,
                None,
            )
        }
        "media.remove" => {
            let mut refs = registry(root, plugin)?;
            refs.retain(|r| r.id != id);
            save(root, plugin, &refs)?;
            Ok(json!({"ok":true}))
        }
        "media.readText" => {
            let src = source_for_id(root, plugin, id)?;
            Ok(
                json!({"content":read_limited_text(Path::new(src["path"].as_str().unwrap()),16*1024*1024,"media text")?}),
            )
        }
        "media.prepareImage" => {
            let src = source_for_id(root, plugin, id)?;
            let path = Path::new(src["path"].as_str().unwrap());
            let meta = fs::metadata(path).map_err(|e| e.to_string())?;
            if !src["mime"].as_str().unwrap_or("").starts_with("image/")
                || meta.len() > 15 * 1024 * 1024
            {
                return Err("Model reference must be an image no larger than 15 MiB.".into());
            }
            let relative = format!(
                "model-inputs/{}.{}",
                id,
                path.extension().unwrap().to_string_lossy()
            );
            let target = resolve_plugin_file_path(root, plugin, &relative)?;
            copy_file_atomically(path, &target)?;
            Ok(json!({"path":relative}))
        }
        "media.copyToWorkspace" => {
            let src = source_for_id(root, plugin, id)?;
            let target = resolve_workspace_file_path(
                root,
                payload["to"]
                    .as_str()
                    .ok_or("Copy destination is required.")?,
            )?;
            Ok(
                json!({"bytes":copy_file_atomically(Path::new(src["path"].as_str().unwrap()),&target)?}),
            )
        }
        _ => Err("This media method requires the Daily desktop host.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workspace_registration_is_sandboxed_and_preserves_source_versions() {
        let root = std::env::temp_dir().join(format!(
            "daily-media-workspace-{}",
            crate::util::unique_stamp()
        ));
        fs::create_dir_all(root.join("incoming")).unwrap();
        fs::write(root.join("incoming/clip.mp4"), b"first").unwrap();
        let register_clip = || {
            dispatch(
                &root,
                "test.media",
                "media.registerWorkspaceFile",
                json!({"path":"incoming/clip.mp4"}),
            )
            .unwrap()
        };
        let first = register_clip();
        assert_eq!(register_clip()["id"], first["id"]);
        assert_eq!(first["pluginFile"], false);
        assert_eq!(
            first["path"],
            json!(root.join("incoming/clip.mp4").canonicalize().unwrap())
        );
        fs::write(root.join("incoming/clip.mp4"), b"second version").unwrap();
        let second = register_clip();
        assert_ne!(first["id"], second["id"]);
        assert_eq!(second["changed"], false);
        assert_eq!(
            dispatch(&root, "test.media", "media.get", json!({"id":first["id"]})).unwrap()
                ["changed"],
            true
        );
        for path in ["../outside.mp4", ".daily/private.mp4", "/tmp/outside.mp4"] {
            assert!(dispatch(
                &root,
                "test.media",
                "media.registerWorkspaceFile",
                json!({"path":path})
            )
            .is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join(".daily"), root.join("private-link")).unwrap();
            assert!(dispatch(
                &root,
                "test.media",
                "media.registerWorkspaceFile",
                json!({"path":"private-link/private.mp4"})
            )
            .is_err());
        }
        let _ = fs::remove_dir_all(root);
    }
    #[test]
    fn references_do_not_copy_and_can_be_relinked() {
        let root =
            std::env::temp_dir().join(format!("daily-media-{}", crate::util::unique_stamp()));
        fs::create_dir_all(&root).unwrap();
        let original = root.join("source.mp4");
        fs::write(&original, b"video").unwrap();
        let item = register(&root, "test.media", original.to_str().unwrap(), false, None).unwrap();
        assert_eq!(item["bytes"], 5);
        assert_eq!(item["available"], true);
        assert_eq!(registry(&root, "test.media").unwrap().len(), 1);
        assert_eq!(
            register(&root, "test.media", original.to_str().unwrap(), false, None).unwrap()["id"],
            item["id"]
        );
        dispatch(
            &root,
            "test.media",
            "media.copyToWorkspace",
            json!({"id":item["id"],"to":"export/clip.mp4"}),
        )
        .unwrap();
        assert_eq!(fs::read(root.join("export/clip.mp4")).unwrap(), b"video");
        assert!(dispatch(
            &root,
            "test.media",
            "media.copyToWorkspace",
            json!({"id":item["id"],"to":"../outside.mp4"})
        )
        .is_err());
        fs::rename(&original, root.join("moved.mp4")).unwrap();
        assert_eq!(
            dispatch(&root, "test.media", "media.get", json!({"id":item["id"]})).unwrap()
                ["available"],
            false
        );
        let linked = register(
            &root,
            "test.media",
            root.join("moved.mp4").to_str().unwrap(),
            false,
            item["id"].as_str(),
        )
        .unwrap();
        assert_eq!(linked["available"], true);
        assert_eq!(linked["id"], item["id"]);
        assert!(source_for_id(&root, "another.plugin", item["id"].as_str().unwrap()).is_err());
        let _ = fs::remove_dir_all(root);
    }
    #[cfg(unix)]
    #[test]
    fn changed_symlink_does_not_redirect_an_existing_reference() {
        let root = std::env::temp_dir().join(format!(
            "daily-media-symlink-{}",
            crate::util::unique_stamp()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("clip.mp4");
        fs::write(&path, b"one").unwrap();
        let item = register(&root, "test", path.to_str().unwrap(), false, None).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(root.join("other.mp4"), b"two").unwrap();
        std::os::unix::fs::symlink(root.join("other.mp4"), &path).unwrap();
        assert!(source_for_id(&root, "test", item["id"].as_str().unwrap()).is_err());
        let _ = fs::remove_dir_all(root);
    }
}
