pub(crate) mod sandbox;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

/// Maps a raster image file extension (without leading dot, case-insensitive) to its MIME type
/// for sandboxed plugin image inputs and media registration.
pub(crate) fn image_mime_for_extension(extension: &str) -> Option<&'static str> {
    if extension.eq_ignore_ascii_case("png") {
        Some("image/png")
    } else if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") {
        Some("image/jpeg")
    } else if extension.eq_ignore_ascii_case("webp") {
        Some("image/webp")
    } else {
        None
    }
}

/// Returns whether a MIME type is accepted for multimodal inline turn images.
pub(crate) fn is_supported_inline_image_mime(mime_type: &str) -> bool {
    matches!(
        mime_type,
        "image/gif" | "image/jpeg" | "image/png" | "image/webp"
    )
}

/// Copies on disk with bounded memory. The destination is replaced only after a successful copy.
pub(crate) fn copy_file_atomically(source: &Path, target: &Path) -> Result<u64, String> {
    let parent = target.parent().ok_or("Copy destination has no parent.")?;
    fs::create_dir_all(parent).map_err(|e| format!("Cannot create copy destination: {e}"))?;
    let temporary = parent.join(format!(
        ".daily-copy-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut input =
            fs::File::open(source).map_err(|e| format!("Cannot open copy source: {e}"))?;
        if !input.metadata().map_err(|e| e.to_string())?.is_file() {
            return Err("Copy source must be a regular file.".into());
        }
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|e| e.to_string())?;
        let bytes = std::io::copy(&mut input, &mut output)
            .map_err(|e| format!("Cannot copy media: {e}"))?;
        output.sync_all().map_err(|e| e.to_string())?;
        drop(output);
        fs::rename(&temporary, target).map_err(|e| format!("Cannot finish copy: {e}"))?;
        if let Ok(directory) = fs::File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(bytes)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub fn atomic_write(path: &Path, contents: impl AsRef<[u8]>) -> Result<(), String> {
    write_atomically(path, contents.as_ref(), false)
}

/// Like [`atomic_write`], for files that hold credentials: the file is readable and writable
/// by its owner only, from the moment it exists.
pub fn atomic_write_private(path: &Path, contents: impl AsRef<[u8]>) -> Result<(), String> {
    write_atomically(path, contents.as_ref(), true)
}

/// Removes group and other access from an existing file or directory. Does nothing where the
/// platform has no such permissions or the path does not exist.
pub fn restrict_to_owner(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = fs::metadata(path) {
            let mode = metadata.permissions().mode();
            if mode & 0o077 != 0 {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o700));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn write_atomically(path: &Path, contents: &[u8], private: bool) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Path does not have a parent directory: {}", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create directory {}: {error}", parent.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("daily-state");
    let temp_path = parent.join(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));

    let result = (|| {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        let mut file = options.open(&temp_path).map_err(|error| {
            format!(
                "Failed to create temporary file {}: {error}",
                temp_path.display()
            )
        })?;
        file.write_all(contents)
            .and_then(|_| file.sync_all())
            .map_err(|error| {
                format!(
                    "Failed to write temporary file {}: {error}",
                    temp_path.display()
                )
            })?;
        drop(file);
        fs::rename(&temp_path, path).map_err(|error| {
            format!(
                "Failed to replace {} with {}: {error}",
                path.display(),
                temp_path.display()
            )
        })?;
        if let Ok(directory) = fs::File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

pub fn read_limited_utf8(path: &Path, limit: usize, label: &str) -> Result<String, String> {
    use std::io::Read;

    let file = fs::File::open(path)
        .map_err(|error| format!("Failed to open {label} {}: {error}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("Failed to inspect {label} {}: {error}", path.display()))?;
    if metadata.len() > limit as u64 {
        return Err(format!(
            "{label} {} exceeds the {limit} byte limit.",
            path.display()
        ));
    }
    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(limit));
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Failed to read {label} {}: {error}", path.display()))?;
    if bytes.len() > limit {
        return Err(format!(
            "{label} {} exceeds the {limit} byte limit.",
            path.display()
        ));
    }
    String::from_utf8(bytes)
        .map_err(|error| format!("{label} {} is not valid UTF-8: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn private_writes_and_restriction_leave_only_owner_access() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "daily-private-write-{}-{}",
            std::process::id(),
            NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let secret = root.join("settings.json");
        atomic_write_private(&secret, "{}").unwrap();
        assert_eq!(mode(&secret), 0o600);
        // Replacing a world-readable file leaves the private one in its place.
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).unwrap();
        atomic_write_private(&secret, "{\"a\":1}").unwrap();
        assert_eq!(mode(&secret), 0o600);

        let existing = root.join("old.json");
        fs::write(&existing, "{}").unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o644)).unwrap();
        restrict_to_owner(&existing);
        assert_eq!(mode(&existing), 0o600);
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        restrict_to_owner(&root);
        assert_eq!(mode(&root), 0o700);
        restrict_to_owner(&root.join("missing"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn streaming_copy_handles_large_files_and_preserves_destination_on_failure() {
        use std::io::{Read, Seek, SeekFrom, Write};
        let root = std::env::temp_dir().join(format!(
            "daily-stream-copy-{}-{}",
            std::process::id(),
            NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("large.mp4");
        let mut file = fs::File::create(&source).unwrap();
        let size = 65 * 1024 * 1024 + 7;
        file.set_len(size).unwrap();
        file.seek(SeekFrom::End(-3)).unwrap();
        file.write_all(b"end").unwrap();
        drop(file);
        let target = root.join("export/large.mp4");
        assert_eq!(copy_file_atomically(&source, &target).unwrap(), size);
        let mut copy = fs::File::open(&target).unwrap();
        copy.seek(SeekFrom::End(-3)).unwrap();
        let mut bytes = [0; 3];
        copy.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"end");
        assert!(copy_file_atomically(&root.join("missing"), &target).is_err());
        assert_eq!(fs::metadata(&target).unwrap().len(), size);
        assert_eq!(fs::read_dir(root.join("export")).unwrap().count(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn atomic_write_replaces_content_without_leaving_temp_files() {
        let root = std::env::temp_dir().join(format!(
            "daily-atomic-write-{}-{}",
            std::process::id(),
            NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let path = root.join("settings.json");
        atomic_write(&path, "first").unwrap();
        atomic_write(&path, "second").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        let _ = fs::remove_dir_all(root);
    }
}
