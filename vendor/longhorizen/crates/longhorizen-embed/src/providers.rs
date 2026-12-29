//! Four-provider usage log locators and bounded-tail readers for Claude, Codex, Antigravity, and Grok.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use longhorizen_core::normalize::{normalize_model, valid_model};
use longhorizen_core::tokens::{
    ParsedUsage, parse_antigravity_jsonl, parse_claude_jsonl, parse_codex_jsonl,
    parse_grok_usage_json,
};
use longhorizen_store::util::home_dir;

/// Default tail read limit for large JSONL transcripts (2 MiB).
pub const DEFAULT_TAIL_MAX_BYTES: usize = 2 * 1024 * 1024;
const FULL_JSONL_MAX_BYTES: usize = 64 * 1024 * 1024;
const GROK_USAGE_MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_SCAN_ENTRIES: usize = 512;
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

/// Reads up to the last `max_bytes` of a UTF-8 file, dropping any leading partial line when truncated.
pub fn read_tail_utf8(path: &Path, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 { return Some(String::new()); }
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let cap = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let truncated = len > cap;
    let start = if truncated { len - cap } else { 0 };
    if start > 0 { file.seek(SeekFrom::Start(start)).ok()?; }
    let mut buf = Vec::with_capacity(usize::try_from(len.saturating_sub(start)).unwrap_or(max_bytes).min(max_bytes));
    file.take(cap).read_to_end(&mut buf).ok()?;
    let slice = if truncated {
        buf.iter().position(|&b| b == b'\n').map_or(&buf[..], |pos| &buf[pos.saturating_add(1)..])
    } else {
        &buf[..]
    };
    Some(String::from_utf8_lossy(slice).into_owned())
}

/// Locates and parses provider token usage for a session across Claude, Codex, Antigravity, or Grok.
pub fn locate_and_read_usage(
    provider: &str,
    session_id: &str,
    worktree_path: Option<&Path>,
    config_dir: Option<&Path>,
    explicit_source: Option<&Path>,
) -> Option<ProviderUsage> {
    let prov = provider.trim().to_ascii_lowercase();
    if let Some(src) = explicit_source.filter(|p| p.is_file()) { return read_provider_file(&prov, src); }
    let sid = session_id.trim();
    if !is_safe_session_id(sid) { return None; }
    let env_dir = |var: &str| std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from);
    let found = match prov.as_str() {
        "claude" => {
            let cfg = config_dir.map(Path::to_path_buf).or_else(|| env_dir("CLAUDE_CONFIG_DIR"));
            locate_cwd_log(cfg.as_deref(), ".claude", "projects", &format!("{sid}.jsonl"), None, worktree_path, CwdEncoding::Claude)
        }
        "codex" => locate_codex_log(sid, config_dir),
        "antigravity" => locate_antigravity_log(sid, config_dir),
        "grok" => {
            let cfg = config_dir.map(Path::to_path_buf).or_else(|| env_dir("GROK_HOME"));
            locate_cwd_log(cfg.as_deref(), ".grok", "sessions", sid, Some("usage.json"), worktree_path, CwdEncoding::Grok)
        }
        _ => None,
    }?;
    read_provider_file(&prov, &found)
}

fn bytes_contains_any(haystack: &[u8], needles: &[&[u8]]) -> bool {
    for (i, &b) in haystack.iter().enumerate() {
        for &needle in needles {
            if let Some(&first) = needle.first()
                && b == first
                && haystack.get(i..).is_some_and(|rest| rest.starts_with(needle))
            {
                return true;
            }
        }
    }
    false
}

/// Streams up to the last `max_bytes` of a UTF-8 JSONL file via `BufReader`, retaining only lines
/// containing at least one byte substring in `needles`.
fn read_filtered_tail_utf8(path: &Path, max_bytes: usize, needles: &[&[u8]]) -> Option<String> {
    if max_bytes == 0 { return Some(String::new()); }
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let cap = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let truncated = len > cap;
    let start = if truncated { len.saturating_sub(cap) } else { 0 };
    if start > 0 { file.seek(SeekFrom::Start(start)).ok()?; }
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(cap));
    let mut line_buf = Vec::new();
    if truncated {
        let _ = reader.read_until(b'\n', &mut line_buf).ok()?;
    }
    let mut out = String::new();
    loop {
        line_buf.clear();
        let n = reader.read_until(b'\n', &mut line_buf).ok()?;
        if n == 0 { break; }
        if bytes_contains_any(&line_buf, needles) {
            out.push_str(&String::from_utf8_lossy(&line_buf));
            if !out.ends_with('\n') { out.push('\n'); }
        }
    }
    Some(out)
}

fn read_provider_file(provider: &str, path: &Path) -> Option<ProviderUsage> {
    let parsed: ParsedUsage = match provider {
        "claude" => parse_claude_jsonl(&read_filtered_tail_utf8(path, FULL_JSONL_MAX_BYTES, &[b"\"usage\""])?),
        "codex" => parse_codex_jsonl(&read_filtered_tail_utf8(path, DEFAULT_TAIL_MAX_BYTES, &[b"token_count", b"\"turn_context\""])?),
        "antigravity" => parse_antigravity_jsonl(&read_filtered_tail_utf8(path, FULL_JSONL_MAX_BYTES, &[b"\"input_tokens\"", b"\"output_tokens\""])?),
        "grok" => parse_grok_usage_json(&read_full_capped(path, GROK_USAGE_MAX_BYTES)?),
        _ => return None,
    };
    let usage = parsed.usage?;
    let served_model = parsed.model.and_then(|raw| { let norm = normalize_model(&raw); valid_model(&norm).then_some(norm) });
    Some(ProviderUsage {
        tokens: usage.total.get(), fresh: usage.fresh.map(|f| f.get()), served_model, source_path: Some(path.to_path_buf()),
    })
}

fn read_full_capped(path: &Path, max_bytes: usize) -> Option<String> {
    let file = File::open(path).ok()?;
    let cap = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let len = file.metadata().ok()?.len();
    if len > cap { return None; }
    let mut buf = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(cap.saturating_add(1)).read_to_end(&mut buf).ok()?;
    if buf.len() > max_bytes { return None; }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[derive(Clone, Copy)]
enum CwdEncoding {
    Claude,
    Grok,
}

fn percent_encode_cwd(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[usize::from(b >> 4)] as char);
            out.push(HEX[usize::from(b & 0x0f)] as char);
        }
    }
    out
}

fn encode_claude_cwd(raw: &str) -> String {
    raw.chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect()
}

fn cwd_bucket_candidates(raw: &str, encoding: CwdEncoding) -> Vec<String> {
    let mut out = Vec::with_capacity(4);
    let mut push_unique = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    match encoding {
        CwdEncoding::Grok => {
            push_unique(percent_encode_cwd(raw));
            let forward = raw.replace('\\', "/");
            if forward != raw {
                push_unique(percent_encode_cwd(&forward));
            }
            push_unique(encode_path_segment(raw, false));
            push_unique(encode_path_segment(raw, true));
        }
        CwdEncoding::Claude => {
            push_unique(encode_claude_cwd(raw));
            push_unique(encode_path_segment(raw, false));
            push_unique(encode_path_segment(raw, true));
        }
    }
    out
}

fn locate_cwd_log(
    config_dir: Option<&Path>,
    dot: &str,
    sub: &str,
    child: &str,
    nested: Option<&str>,
    wt: Option<&Path>,
    encoding: CwdEncoding,
) -> Option<PathBuf> {
    let root = config_dir.map(Path::to_path_buf).or_else(|| home_dir().map(|h| h.join(dot)))?.join(sub);
    let join = |b: PathBuf| nested.map_or_else(|| b.join(child), |f| b.join(child).join(f));
    if let Some(cwd) = wt {
        let raw = cwd.to_string_lossy();
        for bucket in cwd_bucket_candidates(&raw, encoding) {
            let p = join(root.join(bucket));
            if p.is_file() { return Some(p); }
        }
    }
    fs::read_dir(&root).ok()?.flatten().take(MAX_SCAN_ENTRIES)
        .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
        .map(|e| join(e.path()))
        .find(|p| p.is_file())
}

fn locate_codex_log(session_id: &str, config_dir: Option<&Path>) -> Option<PathBuf> {
    let base = config_dir.map(Path::to_path_buf)
        .or_else(|| std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()).map(PathBuf::from))
        .or_else(|| home_dir().map(|h| h.join(".codex")))?;
    let suffix = format!("-{session_id}.jsonl");
    ["sessions", "archived_sessions"].into_iter().find_map(|sub| {
        let root = base.join(sub);
        let mut rem = MAX_SCAN_ENTRIES;
        root.is_dir().then(|| find_codex_rollout(&root, &suffix, 0, &mut rem)).flatten()
    })
}

fn find_codex_rollout(dir: &Path, suffix: &str, depth: usize, rem: &mut usize) -> Option<PathBuf> {
    if depth > CODEX_MAX_DEPTH || *rem == 0 { return None; }
    let mut subdirs = Vec::new();
    for entry in fs::read_dir(dir).ok()?.flatten() {
        if *rem == 0 { break; }
        *rem = rem.saturating_sub(1);
        let path = entry.path();
        if let Ok(ft) = entry.file_type() {
            if ft.is_file() && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rollout-") && n.ends_with(suffix)) {
                return Some(path);
            } else if ft.is_dir() { subdirs.push(path); }
        }
    }
    subdirs.sort();
    subdirs.into_iter().rev().find_map(|sub| (*rem > 0).then(|| find_codex_rollout(&sub, suffix, depth.saturating_add(1), rem)).flatten())
}

fn locate_antigravity_log(session_id: &str, config_dir: Option<&Path>) -> Option<PathBuf> {
    let roots = match config_dir {
        Some(cfg) => vec![cfg.to_path_buf()],
        None => home_dir().map(|h| vec![h.join(".gemini").join("antigravity"), h.join(".gemini").join("antigravity-cli")]).unwrap_or_default(),
    };
    roots.into_iter().map(|r| r.join("brain").join(session_id).join(".system_generated").join("logs").join("transcript.jsonl")).find(|p| p.is_file())
}

fn encode_path_segment(raw: &str, replace_spaces: bool) -> String {
    raw.chars().map(|ch| match ch { ':' | '\\' | '/' => '-', ' ' | '.' if replace_spaces => '-', o => o }).collect()
}

fn is_safe_session_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s != "." && s != ".." && !s.contains("..")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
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
        assert_eq!(encode_path_segment("C:\\my work\\repo.rs", true), "C--my-work-repo-rs");
        assert_eq!(percent_encode_cwd("/srv/my_repo/work tree"), "%2Fsrv%2Fmy_repo%2Fwork%20tree");
        assert_eq!(encode_claude_cwd("/srv/my_repo@v1/sub+dir"), "-srv-my-repo-v1-sub-dir");
    }

    #[test]
    fn locate_cwd_log_direct_hits_linux_grok_and_claude_encodings() {
        let base = std::env::temp_dir().join(format!("lh-cwd-enc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // Grok: percent-encoded Linux path bucket (bypassing the 512-dir scan).
        let grok_wt = Path::new("/srv/work_space/app repo");
        let grok_bucket = percent_encode_cwd(&grok_wt.to_string_lossy());
        let grok_usage = base.join("grok").join("sessions").join(&grok_bucket).join("sess-1").join("usage.json");
        let created_grok = grok_usage.parent().is_some_and(|p| fs::create_dir_all(p).is_ok())
            && fs::write(&grok_usage, r#"{"session":{"inputTokens":12,"outputTokens":8}}"#).is_ok();
        assert!(created_grok);
        let found_grok = locate_cwd_log(
            Some(&base.join("grok")),
            ".grok",
            "sessions",
            "sess-1",
            Some("usage.json"),
            Some(grok_wt),
            CwdEncoding::Grok,
        );
        assert_eq!(found_grok.as_deref(), Some(grok_usage.as_path()));

        // Claude: all non-ASCII-alphanumeric chars replaced with '-'.
        let claude_wt = Path::new("/srv/my_project@2/feat+1");
        let claude_bucket = encode_claude_cwd(&claude_wt.to_string_lossy());
        let claude_log = base.join("claude").join("projects").join(&claude_bucket).join("sess-2.jsonl");
        let created_claude = claude_log.parent().is_some_and(|p| fs::create_dir_all(p).is_ok())
            && fs::write(&claude_log, "{\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}\n").is_ok();
        assert!(created_claude);
        let found_claude = locate_cwd_log(
            Some(&base.join("claude")),
            ".claude",
            "projects",
            "sess-2.jsonl",
            None,
            Some(claude_wt),
            CwdEncoding::Claude,
        );
        assert_eq!(found_claude.as_deref(), Some(claude_log.as_path()));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn filtered_tail_keeps_matching_lines_only() {
        let tmp = std::env::temp_dir().join(format!("lh-prov-filter-{}.jsonl", std::process::id()));
        let content = "{\"noise\":1}\n{\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}\n{\"other\":true}\n";
        if fs::write(&tmp, content).is_ok() {
            let filtered = read_filtered_tail_utf8(&tmp, 1024, &[b"\"usage\""]);
            let _ = fs::remove_file(&tmp);
            assert_eq!(
                filtered.as_deref(),
                Some("{\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}\n")
            );
        }
    }
}
