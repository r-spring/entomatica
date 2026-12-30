//! Strictly read-only sign-in identity extraction for Grok and Antigravity (F93).
//! Attribution: adapted from `src/providerUsage.ts` (`grokSignIn`, `scanLogSignIn`, `antigravitySignIn`),
//! `r-spring/entomatical` (`development/entomatica` @ `1a7e7f0`, GNU GPL version 3).
//! Standalone Rust with bounded reads, email validation, and `mask_email`; never returns tokens.

use crate::util::{fsx, path as upath, text};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{env, fs::{self, File}, io::{Read, Seek, SeekFrom}, path::{Path, PathBuf}, time::UNIX_EPOCH};

const MAX_AUTH_JSON_BYTES: u64 = 1 << 20;
const MAX_AGY_LOG_FILES: usize = 40;
const LOG_SCAN_CHUNK: usize = 64 * 1024;
const LOG_SCAN_OVERLAP: usize = 512;
const LOG_MAX_SCAN_BYTES: u64 = 4 << 20;
const AUTH_NEEDLE: &str = "applyAuthResult: email=";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrokIdentity {
    pub signed_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub email: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")] pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub log_mtime: Option<u64>,
}

pub fn read_grok_identity(grok_home: &Path) -> GrokIdentity {
    let path = grok_home.join("auth.json");
    let Ok(meta) = fs::metadata(&path) else { return GrokIdentity::default(); };
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_AUTH_JSON_BYTES { return GrokIdentity::default(); }
    let Ok(bytes) = fsx::read_capped(&path, MAX_AUTH_JSON_BYTES as usize) else { return GrokIdentity::default(); };
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes) else { return GrokIdentity::default(); };
    let mut fallback = None;
    for entry in root.values() {
        if let Some(id) = parse_grok_auth_entry(entry) {
            if id.email.is_some() { return id; }
            fallback.get_or_insert(id);
        }
    }
    fallback.or_else(|| parse_grok_auth_entry(&Value::Object(root))).unwrap_or_default()
}

fn parse_grok_auth_entry(value: &Value) -> Option<GrokIdentity> {
    if !value.is_object() || (text::json_str(value, "key").is_none() && text::json_str(value, "refresh_token").is_none()) { return None; }
    Some(GrokIdentity { signed_in: true, email: text::json_str(value, "email").and_then(normalize_email) })
}

pub fn read_antigravity_identity(log_dir: &Path) -> AntigravityIdentity {
    let Ok(entries) = fs::read_dir(log_dir) else { return AntigravityIdentity::default(); };
    let mut files: Vec<(u64, u64, PathBuf)> = entries.flatten().filter_map(|e| {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("log") { return None; }
        let m = e.metadata().ok().filter(|m| m.is_file() && m.len() > 0)?;
        Some((m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs(), m.len(), p))
    }).collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.2.cmp(&a.2)));
    for (mtime, size, path) in files.into_iter().take(MAX_AGY_LOG_FILES) {
        if let Some(email) = scan_agy_log_for_email(&path, size) {
            return AntigravityIdentity { email: Some(email), log_mtime: Some(mtime) };
        }
    }
    AntigravityIdentity::default()
}

pub fn read_antigravity_identity_from_dirs(log_dirs: &[PathBuf]) -> AntigravityIdentity {
    log_dirs.iter().rev().map(|d| read_antigravity_identity(d)).filter(|id| id.email.is_some())
        .max_by_key(|id| id.log_mtime.unwrap_or(0)).unwrap_or_default()
}

pub fn default_grok_home() -> Option<PathBuf> {
    env::var_os("GROK_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| upath::user_home().map(|h| h.join(".grok")))
}

pub fn default_antigravity_log_dirs() -> Vec<PathBuf> {
    let Some(h) = upath::user_home() else { return Vec::new(); };
    vec![h.join(".gemini").join("antigravity-cli").join("log"), h.join(".gemini").join("antigravity").join("log")]
}

pub fn mask_email(email: &str) -> String {
    match email.trim().split_once('@').filter(|(l, d)| !l.is_empty() && !d.is_empty()) {
        Some((l, d)) => format!("{}***@{d}", l.chars().next().unwrap()),
        None => "***".into(),
    }
}

fn scan_agy_log_for_email(path: &Path, size: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let (min_start, mut end) = (size.saturating_sub(LOG_MAX_SCAN_BYTES), size);
    let mut buf = vec![0u8; LOG_SCAN_CHUNK + LOG_SCAN_OVERLAP];
    while end > min_start {
        let start = end.saturating_sub(LOG_SCAN_CHUNK as u64).max(min_start);
        let want = (end.saturating_add(LOG_SCAN_OVERLAP as u64).min(size) - start) as usize;
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut got = 0;
        while got < want {
            match file.read(&mut buf[got..want]) { Ok(0) => break, Ok(n) => got += n, Err(_) => return None }
        }
        if got > 0 {
            if let Some(email) = last_auth_email_in_chunk(&String::from_utf8_lossy(&buf[..got])) { return Some(email); }
        }
        end = start;
    }
    None
}

fn last_auth_email_in_chunk(text: &str) -> Option<String> {
    let (mut found, mut off) = (None, 0);
    while let Some(rel) = text[off..].find(AUTH_NEEDLE) {
        let start = off + rel + AUTH_NEEDLE.len();
        let tail = &text[start..];
        let end = tail.find(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | ')' | '}' | ']' | '>')).unwrap_or(tail.len());
        if let Some(email) = normalize_email(&tail[..end]) { found = Some(email); }
        off = start + end;
    }
    found
}

pub fn parse_agy_status_email(printed: &str) -> Option<String> {
    const NEEDLE: &[u8] = b"signed in as ";
    for line in printed.lines() {
        let bytes = line.as_bytes();
        let Some(pos) = bytes.windows(NEEDLE.len()).position(|w| w.eq_ignore_ascii_case(NEEDLE)) else { continue };
        let Some(token) = line[pos + NEEDLE.len()..].split_whitespace().next() else { continue };
        let cleaned = token.trim_start_matches(['(', '[', '{', '\'', '"', '<']).trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '\'', '"', '>']);
        if let Some(email) = normalize_email(cleaned) { return Some(email); }
    }
    None
}

fn normalize_email(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.len() > 254 || s.chars().any(char::is_control) { return None; }
    let (local, domain) = s.split_once('@')?;
    let ok = !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.');
    ok.then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_agy_status_email_handles_status_variants() {
        assert_eq!(parse_agy_status_email("Signed in as Alice@Example.com (Google OAuth).\n").as_deref(), Some("alice@example.com"));
        assert_eq!(parse_agy_status_email("Not signed in.\n"), None);
        assert_eq!(parse_agy_status_email("→ Status: signed in as bob@example.org.\n").as_deref(), Some("bob@example.org"));
        assert_eq!(parse_agy_status_email("Signed in as not-an-email (OAuth).\n"), None);
        assert_eq!(parse_agy_status_email(""), None);
    }
}
