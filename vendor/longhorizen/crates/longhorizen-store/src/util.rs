//! Shared I/O, randomness, environment, and decimal-JSON utilities for `longhorizen-store`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow};
use crate::longhorizen_core::util::{encode_lower_hex, format_scaled_decimal};
use serde_json::Value;
use time::OffsetDateTime;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Reads a UTF-8 JSON file from `path`, stripping any leading UTF-8 BOM.
pub fn read_json_bom(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text))
        .with_context(|| format!("invalid JSON in {}", path.display()))
}

/// Writes `bytes` to a unique sibling temporary file (`pid.seq.tmp`), fsyncs it, and returns its path.
///
/// Creates parent directories as needed and removes the temp file if writing or syncing fails.
pub fn write_temp_synced(target: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(p) = parent {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(p).with_context(|| format!("failed to create directory {}", p.display()))?;
    }
    let name = target.file_name().map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    let pid = std::process::id();
    for _ in 0..16 {
        let tmp_name = format!(".{name}.{pid}.{}.tmp", TEMP_SEQ.fetch_add(1, Ordering::Relaxed));
        let tmp = parent.map_or_else(|| PathBuf::from(&tmp_name), |p| p.join(&tmp_name));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&tmp) {
            Ok(mut f) => {
                if let Err(err) = f.write_all(bytes).and_then(|()| f.sync_all()) {
                    let _ = fs::remove_file(&tmp);
                    return Err(err).with_context(|| format!("failed to write temp file {}", tmp.display()));
                }
                return Ok(tmp);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("failed to create temp file {}", tmp.display())),
        }
    }
    Err(anyhow!("failed to allocate unique temp file for {}", target.display()))
}

/// Generates `n_bytes` of OS cryptographic randomness encoded as `2 * n_bytes` lowercase hex chars.
pub fn random_hex(n_bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; n_bytes];
    getrandom::fill(&mut buf).map_err(|e| anyhow!("getrandom failed: {e}"))?;
    Ok(encode_lower_hex(&buf))
}

fn home_dir_from(
    home: Option<std::ffi::OsString>,
    userprofile: Option<std::ffi::OsString>,
    windows: bool,
) -> Option<PathBuf> {
    let ordered = if windows { [userprofile, home] } else { [home, userprofile] };
    ordered
        .into_iter()
        .flatten()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .find(|p| p.is_absolute())
}

/// Returns the user's home directory, preferring `HOME` on Unix and `USERPROFILE` on Windows.
pub fn home_dir() -> Option<PathBuf> {
    home_dir_from(std::env::var_os("HOME"), std::env::var_os("USERPROFILE"), cfg!(windows))
}

/// Returns the current UTC Unix timestamp in whole seconds.
pub fn now_unix_secs() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

/// Formats `val / 10^decimals` as an exact JSON number without floating-point arithmetic.
pub fn scaled_json_num(val: i64, decimals: u32, trim_zeros: bool) -> Value {
    let text = format_scaled_decimal(val, decimals, trim_zeros);
    serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn home_dir_prefers_home_on_unix() {
        let base = std::env::temp_dir();
        let unix_home = base.join("unix-home");
        let win_home = base.join("win-home");
        let got = home_dir_from(
            Some(OsString::from(&unix_home)),
            Some(OsString::from(&win_home)),
            false,
        );
        assert_eq!(got, Some(unix_home.clone()));
        let fallback = home_dir_from(
            Some(OsString::from("relative")),
            Some(OsString::from(&win_home)),
            false,
        );
        assert_eq!(fallback, Some(win_home.clone()));
        let win = home_dir_from(
            Some(OsString::from(&unix_home)),
            Some(OsString::from(&win_home)),
            true,
        );
        assert_eq!(win, Some(win_home));
    }
}
