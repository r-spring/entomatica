//! Four-provider usage log locators and bounded-tail readers for Claude, Codex, Antigravity, and Grok.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use longhorizen_core::normalize::{normalize_model, valid_model};
use longhorizen_core::tokens::{
    ParsedUsage, parse_antigravity_jsonl, parse_claude_jsonl, parse_codex_jsonl,
    parse_grok_usage_json,
};

/// Default tail read limit for large JSONL transcripts (2 MiB).
pub const DEFAULT_TAIL_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Maximum bytes read from a full Claude/Antigravity JSONL transcript before falling back to tail reading.
const FULL_JSONL_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Maximum bytes read from a Grok `usage.json` summary file.
const GROK_USAGE_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Maximum directory entries examined during a bounded fallback scan of project/session directories.
const MAX_SCAN_ENTRIES: usize = 512;

/// Maximum recursion depth when locating Codex rollout logs under `sessions/` or `archived_sessions/`.
const CODEX_MAX_DEPTH: usize = 5;

/// Extracted token usage and optional normalized model name from a provider log file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderUsage {
    /// Total tokens measured across the session/transcript.
    pub tokens: u64,
    /// Uncached fresh tokens (`<= tokens`), when available.
    pub fresh: Option<u64>,
    /// Normalized served model identifier reported by the transcript, when available.
    pub served_model: Option<String>,
    /// Log file path from which this usage reading was parsed.
    pub source_path: Option<PathBuf>,
}

/// Reads up to the last `max_bytes` of a UTF-8 file without loading multi-hundred-MB logs into memory.
///
/// When the file is larger than `max_bytes`, the leading partial line is dropped so JSONL parsers
/// always start on a complete line boundary. Returns `None` on any I/O error.
pub fn read_tail_utf8(path: &Path, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 {
        return Some(String::new());
    }
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let cap = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let truncated = len > cap;
    let start = if truncated { len - cap } else { 0 };
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let alloc_len = usize::try_from(len.saturating_sub(start))
        .unwrap_or(max_bytes)
        .min(max_bytes);
    let mut buf = Vec::with_capacity(alloc_len);
    file.read_to_end(&mut buf).ok()?;
    let slice = if truncated {
        match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => &buf[pos.saturating_add(1)..],
            None => &buf[..],
        }
    } else {
        &buf[..]
    };
    Some(String::from_utf8_lossy(slice).into_owned())
}

/// Locates and parses provider token usage for a session across Claude, Codex, Antigravity, or Grok.
///
/// When `explicit_source` points to an existing file, it is parsed directly without scanning provider
/// directories. Returns `None` if no matching log exists or no positive token count was measured.
pub fn locate_and_read_usage(
    provider: &str,
    session_id: &str,
    worktree_path: Option<&Path>,
    config_dir: Option<&Path>,
    explicit_source: Option<&Path>,
) -> Option<ProviderUsage> {
    let prov = provider.trim().to_ascii_lowercase();
    if let Some(src) = explicit_source
        && src.is_file()
    {
        return read_provider_file(&prov, src);
    }

    let sid = session_id.trim();
    if !is_safe_session_id(sid) {
        return None;
    }

    let found = match prov.as_str() {
        "claude" => locate_claude_log(sid, worktree_path, config_dir),
        "codex" => locate_codex_log(sid, config_dir),
        "antigravity" => locate_antigravity_log(sid, config_dir),
        "grok" => locate_grok_usage(sid, worktree_path, config_dir),
        _ => None,
    }?;
    read_provider_file(&prov, &found)
}

/// Parses a known provider log file at `path`.
fn read_provider_file(provider: &str, path: &Path) -> Option<ProviderUsage> {
    let parsed: ParsedUsage = match provider {
        "claude" => {
            let text = read_tail_utf8(path, FULL_JSONL_MAX_BYTES)?;
            parse_claude_jsonl(&text)
        }
        "codex" => {
            let text = read_tail_utf8(path, DEFAULT_TAIL_MAX_BYTES)?;
            parse_codex_jsonl(&text)
        }
        "antigravity" => {
            let text = read_tail_utf8(path, FULL_JSONL_MAX_BYTES)?;
            parse_antigravity_jsonl(&text)
        }
        "grok" => {
            let text = read_full_capped(path, GROK_USAGE_MAX_BYTES)?;
            parse_grok_usage_json(&text)
        }
        _ => return None,
    };

    let usage = parsed.usage?;
    let served_model = parsed.model.and_then(|raw| {
        let norm = normalize_model(&raw);
        valid_model(&norm).then_some(norm)
    });
    Some(ProviderUsage {
        tokens: usage.total.get(),
        fresh: usage.fresh.map(|f| f.get()),
        served_model,
        source_path: Some(path.to_path_buf()),
    })
}

fn read_full_capped(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let cap = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if len > cap {
        return None;
    }
    let mut buf = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn locate_claude_log(
    session_id: &str,
    worktree_path: Option<&Path>,
    config_dir: Option<&Path>,
) -> Option<PathBuf> {
    let base = config_dir
        .map(Path::to_path_buf)
        .or_else(|| home_dir().map(|h| h.join(".claude")))?;
    let projects_dir = base.join("projects");
    let filename = format!("{session_id}.jsonl");

    if let Some(cwd) = worktree_path {
        for encoded in candidate_cwd_encodings(cwd) {
            let candidate = projects_dir.join(encoded).join(&filename);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    scan_child_dirs_for_file(&projects_dir, &filename, None)
}

fn locate_codex_log(session_id: &str, config_dir: Option<&Path>) -> Option<PathBuf> {
    let base = config_dir
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os("CODEX_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| home_dir().map(|h| h.join(".codex")))?;
    let suffix = format!("-{session_id}.jsonl");

    for sub in ["sessions", "archived_sessions"] {
        let root = base.join(sub);
        if !root.is_dir() {
            continue;
        }
        let mut remaining = MAX_SCAN_ENTRIES;
        if let Some(found) = find_codex_rollout(&root, &suffix, 0, &mut remaining) {
            return Some(found);
        }
    }
    None
}

fn find_codex_rollout(
    dir: &Path,
    suffix: &str,
    depth: usize,
    remaining: &mut usize,
) -> Option<PathBuf> {
    if depth > CODEX_MAX_DEPTH || *remaining == 0 {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        if *remaining == 0 {
            break;
        }
        *remaining = remaining.saturating_sub(1);
        let path = entry.path();
        if let Ok(ft) = entry.file_type() {
            if ft.is_file() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str())
                    && name.starts_with("rollout-")
                    && name.ends_with(suffix)
                {
                    return Some(path);
                }
            } else if ft.is_dir() {
                subdirs.push(path);
            }
        }
    }
    subdirs.sort();
    for sub in subdirs.into_iter().rev() {
        if *remaining == 0 {
            break;
        }
        if let Some(found) = find_codex_rollout(&sub, suffix, depth.saturating_add(1), remaining) {
            return Some(found);
        }
    }
    None
}

fn locate_antigravity_log(session_id: &str, config_dir: Option<&Path>) -> Option<PathBuf> {
    let mut roots = Vec::new();
    if let Some(cfg) = config_dir {
        roots.push(cfg.to_path_buf());
    } else if let Some(home) = home_dir() {
        let gemini = home.join(".gemini");
        roots.push(gemini.join("antigravity"));
        roots.push(gemini.join("antigravity-cli"));
    }

    for root in roots {
        let candidate = root
            .join("brain")
            .join(session_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn locate_grok_usage(
    session_id: &str,
    worktree_path: Option<&Path>,
    config_dir: Option<&Path>,
) -> Option<PathBuf> {
    let base = config_dir
        .map(Path::to_path_buf)
        .or_else(|| home_dir().map(|h| h.join(".grok")))?;
    let sessions_dir = base.join("sessions");

    if let Some(cwd) = worktree_path {
        for encoded in candidate_cwd_encodings(cwd) {
            let candidate = sessions_dir
                .join(encoded)
                .join(session_id)
                .join("usage.json");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    scan_child_dirs_for_file(&sessions_dir, session_id, Some("usage.json"))
}

fn scan_child_dirs_for_file(
    parent: &Path,
    child_name: &str,
    nested_file: Option<&str>,
) -> Option<PathBuf> {
    let entries = fs::read_dir(parent).ok()?;
    for (seen, entry) in entries.flatten().enumerate() {
        if seen >= MAX_SCAN_ENTRIES {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let mut candidate = entry.path().join(child_name);
        if let Some(file) = nested_file {
            candidate = candidate.join(file);
        }
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn candidate_cwd_encodings(path: &Path) -> Vec<String> {
    let raw = path.to_string_lossy();
    let mut out = Vec::with_capacity(2);
    let dash_all = encode_path_segment(&raw, false);
    let dash_spaces = encode_path_segment(&raw, true);
    out.push(dash_all.clone());
    if dash_spaces != dash_all {
        out.push(dash_spaces);
    }
    out
}

fn encode_path_segment(raw: &str, replace_spaces: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            ':' | '\\' | '/' => out.push('-'),
            ' ' | '.' if replace_spaces => out.push('-'),
            other => out.push(other),
        }
    }
    out
}

fn is_safe_session_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s != "."
        && s != ".."
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_and_safety_checks() {
        assert!(is_safe_session_id("abc-123_def.456"));
        assert!(!is_safe_session_id(""));
        assert!(!is_safe_session_id("../escape"));
        assert!(!is_safe_session_id("a/b"));
        assert!(!is_safe_session_id("a\\b"));
        assert_eq!(encode_path_segment("C:\\work\\repo", false), "C--work-repo");
        assert_eq!(
            encode_path_segment("C:\\my work\\repo.rs", true),
            "C--my-work-repo-rs"
        );
    }
}
