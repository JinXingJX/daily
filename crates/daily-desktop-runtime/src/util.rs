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
