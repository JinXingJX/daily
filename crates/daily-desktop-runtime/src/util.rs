use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(crate) fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub(crate) fn unique_stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

/// Generates `byte_len` cryptographically random bytes encoded as lowercase hex.
pub(crate) fn random_hex(byte_len: usize) -> String {
    let mut bytes = vec![0u8; byte_len];
    if getrandom::fill(&mut bytes).is_err() {
        let stamp = unique_stamp().to_le_bytes();
        let counter = FALLBACK_COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .to_le_bytes();
        for (idx, slot) in bytes.iter_mut().enumerate() {
            *slot = stamp[idx % stamp.len()] ^ counter[idx % counter.len()];
        }
    }
    let mut out = String::with_capacity(byte_len * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Resolves the current user's home directory across Unix and Windows.
pub(crate) fn home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        return Some(PathBuf::from(home));
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        return Some(PathBuf::from(profile));
    }
    match (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH")) {
        (Some(drive), Some(path)) => {
            let mut home = PathBuf::from(drive);
            home.push(path);
            Some(home)
        }
        _ => None,
    }
}

/// Resolves the user-level Daily configuration directory (`DAILY_USER_SETTINGS_DIR` or `~/.daily`).
pub(crate) fn user_daily_dir() -> Result<PathBuf, String> {
    if let Some(directory) = std::env::var_os("DAILY_USER_SETTINGS_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(directory);
    }
    let home = home_dir().ok_or_else(|| {
        "Failed to resolve the user home directory for settings scope.".to_string()
    })?;
    Ok(home.join(crate::limits::APP_PRIVATE_DIR_NAME))
}

/// Generates a random RFC 4122 version 4 UUID using OS randomness.
pub(crate) fn new_uuid_v4() -> Result<String, String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| format!("Could not generate UUID: {error}"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::with_capacity(36);
    for (index, byte) in bytes.into_iter().enumerate() {
        if [4, 6, 8, 10].contains(&index) {
            id.push('-');
        }
        let _ = write!(id, "{byte:02x}");
    }
    Ok(id)
}

/// Validates a 1..=64 ASCII slug identifier (`[A-Za-z0-9_-]`).
pub(crate) fn valid_slug_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Trims `input` and truncates it to at most `limit` Unicode scalar values with `...`.
pub(crate) fn compact_text(input: &str, limit: usize) -> String {
    let trimmed = input.trim();
    if trimmed.chars().count() <= limit {
        return trimmed.to_string();
    }
    let snippet = trimmed.chars().take(limit).collect::<String>();
    format!("{snippet}...")
}

/// Returns `PATH` augmented with standard user and Homebrew binary directories.
pub(crate) fn augmented_path_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).collect())
        .unwrap_or_default();
    if let Some(home) = home_dir() {
        for extra in [
            home.join(".local/bin"),
            home.join(".cargo/bin"),
            home.join(".npm-global/bin"),
            home.join(".bun/bin"),
        ] {
            if !dirs.contains(&extra) {
                dirs.push(extra);
            }
        }
    }
    for system_dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        let path = PathBuf::from(system_dir);
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    dirs
}

/// Reads a single newline-delimited line from an async buffered reader with a hard byte cap.
pub(crate) async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    limit: usize,
    limit_error: &str,
) -> std::io::Result<usize> {
    use tokio::io::AsyncBufReadExt;
    let mut total = 0;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let take = newline.map_or(available.len(), |idx| idx + 1);
        if total.saturating_add(take) > limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                limit_error,
            ));
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        total += take;
        if newline.is_some() {
            return Ok(total);
        }
    }
}
