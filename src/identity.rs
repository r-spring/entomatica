//! Strictly read-only sign-in identity extraction for Grok and Antigravity (F93).
//!
//! - Grok: reads `<GROK_HOME>/auth.json` and extracts `signed_in` and normalized lowercase `email`.
//!   Tokens (`key`, `refresh_token`, etc.) are NEVER returned, logged, or retained.
//! - Antigravity: scans the newest `*.log` files under `~/.gemini/antigravity-cli/log` (or an
//!   explicit directory) backwards from EOF for the latest `applyAuthResult: email=` entry.
//!
//! NEVER writes, creates, modifies, or touches anything inside any provider folder.
//!
//! Attribution: file locations, JSON schema inspection, and backwards chunked log scanning are
//! adapted from `src/providerUsage.ts` (`grokSignIn`, `scanLogSignIn`,
//! `antigravitySignIn`), from `r-spring/entomatical` (`development/entomatica` at revision
//! `1a7e7f0`, licensed under GNU GPL version 3 per `LICENSE`).
//!
//! Summary of changes: clean standalone Rust implementation with bounded reads, email validation,
//! masking helper (`mask_email`), and safe error handling that never leaks raw auth contents.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::env;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Maximum `auth.json` size read (1 MiB).
const MAX_AUTH_JSON_BYTES: u64 = 1 << 20;
/// Maximum number of newest `.log` files inspected for Antigravity sign-in lines.
const MAX_AGY_LOG_FILES: usize = 40;
/// Backwards scan chunk size (64 KiB, matching `providerUsage.ts`).
const LOG_SCAN_CHUNK: usize = 64 * 1024;
/// Overlap between adjacent backwards chunks so a boundary-straddling line is never split.
const LOG_SCAN_OVERLAP: usize = 256;
/// Maximum bytes scanned backwards from EOF per log file (4 MiB, matching `providerUsage.ts`).
const LOG_MAX_SCAN_BYTES: u64 = 4 << 20;
const AUTH_NEEDLE: &str = "applyAuthResult: email=";

/// Read-only sign-in identity extracted from a Grok home's `auth.json` (F93).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrokIdentity {
    pub signed_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// Read-only sign-in identity extracted from Antigravity `agy` log files (F93).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Last-modified time (Unix seconds) of the log file containing the latest sign-in line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_mtime: Option<u64>,
}

/// Read Grok sign-in state and email from `<grok_home>/auth.json` (strictly read-only).
/// Any token field (`key`, `refresh_token`, etc.) is inspected only for non-emptiness and dropped.
/// Missing, unreadable, or malformed files return `GrokIdentity { signed_in: false, email: None }`.
pub fn read_grok_identity(grok_home: &Path) -> GrokIdentity {
    let path = grok_home.join("auth.json");
    let Ok(file) = File::open(&path) else {
        return GrokIdentity::default();
    };
    let Ok(meta) = file.metadata() else {
        return GrokIdentity::default();
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_AUTH_JSON_BYTES {
        return GrokIdentity::default();
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    if file.take(MAX_AUTH_JSON_BYTES).read_to_end(&mut bytes).is_err() {
        return GrokIdentity::default();
    }
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes) else {
        return GrokIdentity::default();
    };

    let mut fallback: Option<GrokIdentity> = None;
    // Standard Grok CLI layout: top-level map of profile/host entries `{ key | refresh_token, email }`.
    for entry in root.values() {
        if let Some(id) = parse_grok_auth_entry(entry) {
            if id.email.is_some() {
                return id;
            }
            if fallback.is_none() {
                fallback = Some(id);
            }
        }
    }
    if let Some(id) = fallback {
        return id;
    }
    // Defensive fallback if `auth.json` is a single flat object.
    if let Some(id) = parse_grok_auth_entry(&Value::Object(root)) {
        return id;
    }
    GrokIdentity::default()
}

fn parse_grok_auth_entry(value: &Value) -> Option<GrokIdentity> {
    let obj = value.as_object()?;
    let has_cred = has_nonempty_str(obj, "key") || has_nonempty_str(obj, "refresh_token");
    if !has_cred {
        return None;
    }
    let email = obj
        .get("email")
        .and_then(Value::as_str)
        .and_then(normalize_email);
    Some(GrokIdentity {
        signed_in: true,
        email,
    })
}

fn has_nonempty_str(map: &serde_json::Map<String, Value>, key: &str) -> bool {
    map.get(key)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

/// Read the latest Antigravity sign-in email from `*.log` files in `log_dir` (strictly read-only).
/// Never treats startup `"You are not logged into Antigravity."` lines as signed out.
pub fn read_antigravity_identity(log_dir: &Path) -> AntigravityIdentity {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return AntigravityIdentity::default();
    };
    let mut files: Vec<(u64, u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("log") {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() || meta.len() == 0 {
                return None;
            }
            let mtime = meta
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_secs();
            Some((mtime, meta.len(), path))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.2.cmp(&a.2)));

    for (mtime, size, path) in files.into_iter().take(MAX_AGY_LOG_FILES) {
        if let Some(email) = scan_agy_log_for_email(&path, size) {
            return AntigravityIdentity {
                email: Some(email),
                log_mtime: Some(mtime),
            };
        }
    }
    AntigravityIdentity::default()
}

/// Read Antigravity identity across multiple log directories, preferring the newest matching log.
pub fn read_antigravity_identity_from_dirs(log_dirs: &[PathBuf]) -> AntigravityIdentity {
    let mut best: Option<AntigravityIdentity> = None;
    for dir in log_dirs {
        let found = read_antigravity_identity(dir);
        if found.email.is_some() {
            let replace = match &best {
                None => true,
                Some(prev) => found.log_mtime.unwrap_or(0) > prev.log_mtime.unwrap_or(0),
            };
            if replace {
                best = Some(found);
            }
        }
    }
    best.unwrap_or_default()
}

/// Default Grok home directory (`$GROK_HOME` or `<home>/.grok`).
pub fn default_grok_home() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("GROK_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    crate::discover::user_home().map(|h| h.join(".grok"))
}

/// Default Antigravity log directories (`~/.gemini/antigravity-cli/log`, `~/.gemini/antigravity/log`).
pub fn default_antigravity_log_dirs() -> Vec<PathBuf> {
    let Some(home) = crate::discover::user_home() else {
        return Vec::new();
    };
    vec![
        home.join(".gemini").join("antigravity-cli").join("log"),
        home.join(".gemini").join("antigravity").join("log"),
    ]
}

/// Mask an email address for safe diagnostic logs (e.g. `alice@example.com` -> `a***@example.com`).
pub fn mask_email(email: &str) -> String {
    let Some((local, domain)) = email.trim().split_once('@') else {
        return "***".to_owned();
    };
    if local.is_empty() || domain.is_empty() {
        return "***".to_owned();
    }
    let first: String = local.chars().take(1).collect();
    format!("{first}***@{domain}")
}

fn scan_agy_log_for_email(path: &Path, size: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let min_start = size.saturating_sub(LOG_MAX_SCAN_BYTES);
    let mut end = size;
    let mut buf = vec![0u8; LOG_SCAN_CHUNK + LOG_SCAN_OVERLAP];

    while end > min_start {
        let start = end.saturating_sub(LOG_SCAN_CHUNK as u64).max(min_start);
        let read_end = end.saturating_add(LOG_SCAN_OVERLAP as u64).min(size);
        let want = (read_end - start) as usize;
        if buf.len() < want {
            buf.resize(want, 0);
        }
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut got = 0usize;
        while got < want {
            match file.read(&mut buf[got..want]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(_) => return None,
            }
        }
        if got > 0 {
            let text = String::from_utf8_lossy(&buf[..got]);
            if let Some(email) = last_auth_email_in_chunk(&text) {
                return Some(email);
            }
        }
        end = start;
    }
    None
}

fn last_auth_email_in_chunk(text: &str) -> Option<String> {
    let mut found: Option<String> = None;
    let mut offset = 0usize;
    while let Some(rel) = text[offset..].find(AUTH_NEEDLE) {
        let start = offset + rel + AUTH_NEEDLE.len();
        let tail = &text[start..];
        let token_end = tail
            .find(|c: char| {
                c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | ')' | '}' | ']' | '>')
            })
            .unwrap_or(tail.len());
        if let Some(email) = normalize_email(&tail[..token_end]) {
            found = Some(email);
        }
        offset = start + token_end;
    }
    found
}

fn normalize_email(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.len() > 254 || s.chars().any(char::is_control) {
        return None;
    }
    let (local, domain) = s.split_once('@')?;
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
    {
        return None;
    }
    Some(s)
}
