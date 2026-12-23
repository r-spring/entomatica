//! Context stores for tasks: Obsidian local Markdown vaults (F85) and Asana projects/tasks (F64).
//!
//! Adapted in behaviour from `src/obsidian.ts` and
//! `src/asana.ts` in r-spring/entomatical `development/entomatica` at
//! 1a7e7f0 (GNU GPL version 3, by its LICENSE file).
//!
//! What is kept:
//! - Obsidian: recursive `.md` vault scanning excluding hidden folders and symlinks, bounded caps
//!   (500 notes / 1,000 directories by default), strict path-traversal and symlink guards, first
//!   6,000-character initial prompt context injection, collision-free note creation with Windows
//!   reserved-name handling, and concise completion summary appending (up to 3,000 characters of
//!   the last reply) without recreating missing notes or overwriting existing notes.
//! - Asana: workspace/project/open-task listing with bounded pagination (up to 5 pages of 100),
//!   task context formatting (description capped at 6,000 characters + latest 10 comments capped
//!   at 800 characters each), task creation, completion comment posting, and project GID parsing.
//!
//! What differs in this new Rust implementation:
//! - Adds explicit scan coverage warnings (`truncated`, `warning`), directory depth and file size
//!   caps, and a zero-copy YAML frontmatter parser for Obsidian notes.
//! - Uses full-path `curl` (`curl.exe` on Windows, `CREATE_NO_WINDOW`) with `--config -` on stdin
//!   for Asana HTTP calls so bearer tokens never appear on the process command line or on disk;
//!   tokens are resolved only from environment variables or a credential command (`secret get`)
//!   and are never stored in `.entomatica` or git.
//! - Uses UTF-8 character-boundary safe truncation (`char_indices`) throughout and gates finish
//!   write-back behind an explicit opt-in flag.

use crate::program;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Maximum Unicode characters injected from an Obsidian note or Asana task description.
pub const CONTEXT_CHAR_CAP: usize = 6_000;
/// Maximum Unicode characters per Asana comment included in injected context.
pub const ASANA_COMMENT_CHAR_CAP: usize = 800;
/// Maximum recent Asana comments included in injected context.
pub const ASANA_MAX_COMMENTS: usize = 10;
/// Maximum Unicode characters of a task's last reply appended or posted on Finish/Done.
pub const REPLY_CHAR_CAP: usize = 3_000;

/// Default maximum `.md` notes returned by a single vault scan.
pub const DEFAULT_MAX_NOTES: usize = 500;
/// Default maximum directories visited during a single vault scan.
pub const DEFAULT_MAX_DIRS: usize = 1_000;
/// Default maximum subdirectory depth relative to the vault root.
pub const DEFAULT_MAX_DEPTH: usize = 16;
/// Default maximum note file size in bytes considered during a vault scan (10 MiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Maximum bytes read from an Obsidian note when building prompt context (128 KiB).
pub const MAX_NOTE_READ_BYTES: u64 = 128 * 1024;
/// Maximum bytes read from the top of a note when indexing frontmatter during a scan.
const MAX_FRONTMATTER_SCAN_BYTES: u64 = 4 * 1024;
/// Maximum Unicode characters copied from frontmatter `title` into prompt context.
const FRONTMATTER_TITLE_CHAR_CAP: usize = 200;
/// Maximum Unicode characters copied from joined frontmatter `tags` into prompt context.
const FRONTMATTER_TAGS_CHAR_CAP: usize = 300;
/// Timeout for credential commands invoked by [`resolve_asana_token`].
const CREDENTIAL_CMD_TIMEOUT_SECS: u64 = 15;
/// Maximum bytes read from a credential command's stdout.
const MAX_CREDENTIAL_STDOUT_BYTES: u64 = 16 * 1024;
/// Maximum bytes buffered from Asana `curl` stdout per request.
const MAX_CURL_STDOUT_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum bytes buffered from Asana `curl` stderr per request.
const MAX_CURL_STDERR_BYTES: u64 = 64 * 1024;

const ASANA_API_BASE: &str = "https://app.asana.com/api/1.0";
const ASANA_PAGE_LIMIT: usize = 100;
const ASANA_MAX_PAGES: usize = 5;
const ASANA_DEFAULT_TIMEOUT_SECS: u64 = 20;

/// Persistent link metadata stored on a task fact (`context`). Deliberately holds NO tokens.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContextLink {
    Obsidian {
        folder: PathBuf,
        note: String,
        /// Opt-in: append a concise completion summary section on Finish/Done.
        #[serde(default)]
        write_back: bool,
    },
    Asana {
        task_gid: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_gid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        /// Opt-in: post a completion comment back to the Asana task on Finish.
        #[serde(default)]
        write_back: bool,
    },
}

/// Concise completion details appended to an Obsidian note or posted to an Asana task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionSummary {
    pub task_id: u32,
    pub title: String,
    pub branch: Option<String>,
    pub target_branch: Option<String>,
    pub last_reply: Option<String>,
    pub timestamp_utc: String,
}

/// Result of attempting completion write-back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteBackOutcome {
    /// Summary was appended to Obsidian or posted to Asana.
    Written,
    /// Link existed, but write-back opt-in was false; nothing was modified or sent.
    SkippedNotOptedIn,
}

/// UTF-8 character-boundary safe truncation returning `(prefix, was_truncated)` with zero copies.
pub fn truncate_chars(text: &str, max_chars: usize) -> (&str, bool) {
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => (&text[..byte_idx], true),
        None => (text, false),
    }
}

/// Formats `n` with ASCII thousands separators (e.g. `6000` -> `"6,000"`).
fn format_count(n: usize) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Current UTC time as an ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn utc_now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format_utc_iso(secs)
}

/// Formats seconds since the Unix epoch as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_utc_iso(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64 + 719_468;
    let sod = seconds % 86_400;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Joins a task's base prompt with an injected context block without duplicating blank lines.
pub fn inject_context(base_prompt: &str, context_block: &str) -> String {
    let base = base_prompt.trim_end();
    let ctx = context_block.trim_start_matches(['\r', '\n']);
    if base.is_empty() {
        return ctx.to_owned();
    }
    if ctx.is_empty() {
        return base.to_owned();
    }
    format!("{base}\n\n{ctx}")
}

/// Shared concise completion body used for both Obsidian result sections and Asana comments.
pub fn format_completion_comment(summary: &CompletionSummary) -> String {
    let mut lines = Vec::new();
    let merge_note = match (&summary.branch, &summary.target_branch) {
        (Some(b), Some(t)) if !b.is_empty() && !t.is_empty() => {
            format!(": {b} was merged into {t}")
        }
        (Some(b), _) if !b.is_empty() => format!(": {b} was merged"),
        _ => String::new(),
    };
    lines.push(format!(
        "Entomatica finished \"{}\" (task #{}){}.",
        summary.title.replace(['\r', '\n'], " ").trim(),
        summary.task_id,
        merge_note
    ));
    if let Some(reply) = summary.last_reply.as_deref().map(str::trim) {
        if !reply.is_empty() {
            let (prefix, cut) = truncate_chars(reply, REPLY_CHAR_CAP);
            lines.push(String::new());
            lines.push("Last reply:".to_owned());
            if cut {
                lines.push(format!(
                    "{prefix}… (cut at {} characters)",
                    format_count(REPLY_CHAR_CAP)
                ));
            } else {
                lines.push(prefix.to_owned());
            }
        }
    }
    lines.join("\n")
}

// =================================================================================================
// F85: Obsidian Context Store
// =================================================================================================

/// A link to one Markdown note inside a local Obsidian vault or folder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ObsidianLink {
    pub folder: PathBuf,
    pub note: String,
}

/// Configurable safety bounds for scanning an Obsidian vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOptions {
    pub max_notes: usize,
    pub max_dirs: usize,
    pub max_depth: usize,
    pub max_file_bytes: u64,
    /// When true, reads up to 4 KiB of each note to extract frontmatter `title` and `tags`.
    pub read_frontmatter: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            max_notes: DEFAULT_MAX_NOTES,
            max_dirs: DEFAULT_MAX_DIRS,
            max_depth: DEFAULT_MAX_DEPTH,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            read_frontmatter: false,
        }
    }
}

/// One Markdown note discovered in a vault scan.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ObsidianNoteEntry {
    /// Relative path inside the vault root using forward slashes (`/`).
    pub rel_path: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// Output of scanning an Obsidian vault, with explicit truncation and coverage warnings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultScan {
    pub root: PathBuf,
    pub notes: Vec<ObsidianNoteEntry>,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub dirs_visited: usize,
    pub skipped_symlinks: usize,
    pub skipped_oversized: usize,
}

/// Zero-copy YAML frontmatter extracted from the top of a Markdown note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frontmatter<'a> {
    /// Raw YAML slice between opening and closing delimiters, if valid frontmatter was present.
    pub raw: Option<&'a str>,
    /// Top-level scalar `key: value` pairs, borrowing directly from the input string.
    pub fields: Vec<(&'a str, &'a str)>,
    /// Top-level list fields (`tags: [a, b]` or block `- item` lists), borrowing from the input.
    pub lists: Vec<(&'a str, Vec<&'a str>)>,
    /// Note body after the closing frontmatter delimiter (or the whole input when none).
    pub body: &'a str,
}

impl<'a> Frontmatter<'a> {
    /// Case-insensitive ASCII lookup of a scalar frontmatter field.
    pub fn get(&self, key: &str) -> Option<&'a str> {
        self.fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| *v)
    }

    /// Case-insensitive ASCII lookup of a list frontmatter field.
    pub fn list(&self, key: &str) -> Option<&[&'a str]> {
        self.lists
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, items)| items.as_slice())
    }

    /// Frontmatter `title`, if present and non-empty.
    pub fn title(&self) -> Option<&'a str> {
        self.get("title").filter(|s| !s.is_empty())
    }

    /// Tags declared via `tags:` (list or comma-separated scalar) or `tag:`.
    pub fn tags(&self) -> Vec<&'a str> {
        if let Some(items) = self.list("tags").or_else(|| self.list("tag")) {
            return items.iter().copied().filter(|s| !s.is_empty()).collect();
        }
        if let Some(raw) = self.get("tags").or_else(|| self.get("tag")) {
            return raw
                .split(',')
                .map(|part| strip_matching_quotes(part.trim()))
                .filter(|s| !s.is_empty())
                .collect();
        }
        Vec::new()
    }
}

/// Parses optional YAML frontmatter from the start of a Markdown note using zero-copy slices.
///
/// Only recognises a `---` fence on the very first line (after an optional UTF-8 BOM) closed by
/// `---` or `...` on its own line. Unclosed fences are treated as plain Markdown body.
pub fn parse_frontmatter<'a>(input: &'a str) -> Frontmatter<'a> {
    let s = input.strip_prefix('\u{feff}').unwrap_or(input);
    let empty = || Frontmatter {
        raw: None,
        fields: Vec::new(),
        lists: Vec::new(),
        body: s,
    };

    let Some((first_line, rest_offset)) = next_line_slice(s, 0) else {
        return empty();
    };
    if first_line.trim_end_matches([' ', '\t']) != "---" {
        return empty();
    }

    let yaml_start = rest_offset;
    let mut pos = rest_offset;
    let mut closing: Option<(usize, usize)> = None;
    while pos < s.len() {
        let line_start = pos;
        let Some((line, next_pos)) = next_line_slice(s, pos) else {
            break;
        };
        let trimmed = line.trim_end_matches([' ', '\t']);
        if trimmed == "---" || trimmed == "..." {
            closing = Some((line_start, next_pos));
            break;
        }
        pos = next_pos;
    }

    let Some((yaml_end, body_start)) = closing else {
        return empty();
    };

    let raw = &s[yaml_start..yaml_end];
    let body = &s[body_start..];
    let mut fields: Vec<(&'a str, &'a str)> = Vec::new();
    let mut lists: Vec<(&'a str, Vec<&'a str>)> = Vec::new();
    let mut active_list_key: Option<&'a str> = None;

    let mut cur = 0;
    while cur < raw.len() {
        let Some((line, next)) = next_line_slice(raw, cur) else {
            break;
        };
        cur = next;

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Indented block sequence item belonging to the preceding `key:` line.
        if let Some(list_key) = active_list_key {
            if line.starts_with([' ', '\t']) {
                if let Some(after_dash) = trimmed.strip_prefix('-') {
                    if after_dash.is_empty() || after_dash.starts_with([' ', '\t']) {
                        let item = clean_yaml_scalar(after_dash.trim());
                        if !item.is_empty() {
                            push_list_item(&mut lists, list_key, item);
                        }
                        continue;
                    }
                }
            }
            // Non-indented or non-list line closes the active block list.
            if !line.starts_with([' ', '\t']) {
                active_list_key = None;
            } else {
                continue;
            }
        }

        // Skip nested indented mappings we do not flatten into top-level keys.
        if line.starts_with([' ', '\t']) {
            continue;
        }

        let Some(colon) = line.find(':') else {
            continue;
        };
        let key = line[..colon].trim();
        if key.is_empty() {
            continue;
        }
        let value_raw = line[colon + 1..].trim();
        if value_raw.is_empty() || value_raw.starts_with('#') {
            active_list_key = Some(key);
            continue;
        }
        if value_raw.starts_with('[') && value_raw.ends_with(']') {
            let inner = &value_raw[1..value_raw.len() - 1];
            let items = parse_inline_yaml_list(inner);
            lists.push((key, items));
            continue;
        }
        let scalar = clean_yaml_scalar(value_raw);
        fields.push((key, scalar));
    }

    Frontmatter {
        raw: Some(raw),
        fields,
        lists,
        body,
    }
}

fn next_line_slice(s: &str, start: usize) -> Option<(&str, usize)> {
    if start >= s.len() {
        return None;
    }
    let rem = &s[start..];
    match rem.find('\n') {
        Some(rel_nl) => {
            let line = rem[..rel_nl].strip_suffix('\r').unwrap_or(&rem[..rel_nl]);
            Some((line, start + rel_nl + 1))
        }
        None => {
            let line = rem.strip_suffix('\r').unwrap_or(rem);
            Some((line, s.len()))
        }
    }
}

fn strip_matching_quotes(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn clean_yaml_scalar(s: &str) -> &str {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return "";
    }
    let first = trimmed.as_bytes()[0];
    if first == b'"' || first == b'\'' {
        // Find matching closing quote (respecting backslash escapes inside double quotes).
        let bytes = trimmed.as_bytes();
        let mut i = 1;
        while i < bytes.len() {
            if first == b'"' && bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == first {
                return &trimmed[1..i];
            }
            i += 1;
        }
        return strip_matching_quotes(trimmed);
    }
    // Unquoted scalar: strip trailing `# comment` preceded by whitespace.
    let mut prev_ws = false;
    for (idx, ch) in trimmed.char_indices() {
        if ch == '#' && prev_ws {
            return trimmed[..idx].trim_end();
        }
        prev_ws = ch == ' ' || ch == '\t';
    }
    trimmed
}

fn parse_inline_yaml_list(inner: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let bytes = inner.as_bytes();
    let mut start = 0;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if q == b'"' && b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b',' {
                    let item = clean_yaml_scalar(&inner[start..i]);
                    if !item.is_empty() {
                        items.push(item);
                    }
                    start = i + 1;
                }
            }
        }
        i += 1;
    }
    if start < inner.len() {
        let item = clean_yaml_scalar(&inner[start..]);
        if !item.is_empty() {
            items.push(item);
        }
    }
    items
}

fn push_list_item<'a>(lists: &mut Vec<(&'a str, Vec<&'a str>)>, key: &'a str, item: &'a str) {
    if let Some((_, existing)) = lists.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
        existing.push(item);
    } else {
        lists.push((key, vec![item]));
    }
}

/// Directory names skipped during Obsidian vault scanning.
fn is_skipped_entry(name: &str) -> bool {
    matches!(name, ".obsidian" | ".git" | ".trash") || name.starts_with('.')
}

fn is_markdown_file(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

/// Recursively scans an Obsidian vault for `.md` notes, skipping `.obsidian`, `.git`, `.trash`,
/// hidden entries, and symbolic links, with explicit count/depth/size caps and warnings.
pub fn scan_vault(vault_root: &Path, opts: &ScanOptions) -> Result<VaultScan> {
    ensure!(
        vault_root.is_absolute(),
        "Obsidian vault folder must be an absolute path"
    );
    let root = fs::canonicalize(vault_root)
        .with_context(|| format!("Cannot open Obsidian vault {}", vault_root.display()))?;
    ensure!(
        root.is_dir(),
        "Obsidian vault {} is not a directory",
        vault_root.display()
    );

    let mut notes = Vec::new();
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.clone(), String::new(), 0)];
    let mut dirs_visited: usize = 0;
    let mut skipped_symlinks: usize = 0;
    let mut skipped_oversized: usize = 0;
    let mut read_errors: usize = 0;
    let mut hit_note_cap = false;
    let mut hit_dir_cap = false;
    let mut hit_depth_cap = false;

    while let Some((dir_path, rel_prefix, depth)) = stack.pop() {
        if dirs_visited >= opts.max_dirs {
            hit_dir_cap = true;
            break;
        }
        dirs_visited += 1;

        let read_dir = match fs::read_dir(&dir_path) {
            Ok(rd) => rd,
            Err(err) if rel_prefix.is_empty() => {
                return Err(err)
                    .with_context(|| format!("Cannot read Obsidian vault {}", dir_path.display()));
            }
            Err(_) => {
                read_errors += 1;
                continue;
            }
        };

        let mut entries = Vec::new();
        for item in read_dir {
            let Ok(entry) = item else {
                read_errors += 1;
                continue;
            };
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if is_skipped_entry(name) {
                continue;
            }
            entries.push((name.to_owned(), entry));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let mut subdirs = Vec::new();
        for (name, entry) in entries {
            let Ok(ft) = entry.file_type() else {
                read_errors += 1;
                continue;
            };
            if ft.is_symlink() {
                skipped_symlinks += 1;
                continue;
            }
            let rel = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };
            if ft.is_dir() {
                if depth >= opts.max_depth {
                    hit_depth_cap = true;
                    continue;
                }
                subdirs.push((entry.path(), rel, depth + 1));
            } else if ft.is_file() && is_markdown_file(&name) {
                let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
                if size_bytes > opts.max_file_bytes {
                    skipped_oversized += 1;
                    continue;
                }
                if notes.len() >= opts.max_notes {
                    hit_note_cap = true;
                    break;
                }
                let (title, tags) = if opts.read_frontmatter {
                    read_note_frontmatter_summary(&entry.path())
                } else {
                    (None, Vec::new())
                };
                notes.push(ObsidianNoteEntry {
                    rel_path: rel,
                    size_bytes,
                    title,
                    tags,
                });
            }
        }

        if hit_note_cap {
            break;
        }
        // Push in reverse so lexicographically earlier folders are popped first.
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }

    notes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    let truncated = hit_note_cap || hit_dir_cap || hit_depth_cap;

    let mut reasons = Vec::new();
    if hit_note_cap {
        reasons.push(format!(
            "stopped at the {} note limit",
            format_count(opts.max_notes)
        ));
    }
    if hit_dir_cap {
        reasons.push(format!(
            "stopped at the {} directory limit",
            format_count(opts.max_dirs)
        ));
    }
    if hit_depth_cap {
        reasons.push(format!(
            "skipped subdirectories deeper than {} levels",
            opts.max_depth
        ));
    }
    if skipped_oversized > 0 {
        reasons.push(format!(
            "skipped {skipped_oversized} note{} larger than {} bytes",
            if skipped_oversized == 1 { "" } else { "s" },
            format_count(opts.max_file_bytes as usize)
        ));
    }
    if skipped_symlinks > 0 {
        reasons.push(format!(
            "skipped {skipped_symlinks} symbolic link{}",
            if skipped_symlinks == 1 { "" } else { "s" }
        ));
    }
    if read_errors > 0 {
        reasons.push(format!(
            "could not read {read_errors} folder{} or entr{}",
            if read_errors == 1 { "" } else { "s" },
            if read_errors == 1 { "y" } else { "ies" }
        ));
    }
    let warning = if reasons.is_empty() {
        None
    } else {
        Some(format!(
            "Obsidian vault scan incomplete: {}.",
            reasons.join("; ")
        ))
    };

    Ok(VaultScan {
        root,
        notes,
        truncated,
        warning,
        dirs_visited,
        skipped_symlinks,
        skipped_oversized,
    })
}

fn read_note_frontmatter_summary(path: &Path) -> (Option<String>, Vec<String>) {
    let Ok(file) = open_nofollow_read(path) else {
        return (None, Vec::new());
    };
    let mut buf = Vec::new();
    if file
        .take(MAX_FRONTMATTER_SCAN_BYTES)
        .read_to_end(&mut buf)
        .is_err()
    {
        return (None, Vec::new());
    }
    let text = String::from_utf8_lossy(&buf);
    let fm = parse_frontmatter(&text);
    (
        fm.title().map(str::to_owned),
        fm.tags().into_iter().map(str::to_owned).collect(),
    )
}

/// Checks whether two folder paths refer to the same directory (handling Windows case/spelling).
pub fn same_folder(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let resolved = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let text = strip_extended_prefix(&resolved.to_string_lossy()).replace('\\', "/");
        if cfg!(windows) {
            text.to_ascii_lowercase()
        } else {
            text
        }
    };
    norm(a) == norm(b)
}

fn strip_extended_prefix(path: &str) -> &str {
    path.strip_prefix(r"\\?\UNC\")
        .or_else(|| path.strip_prefix(r"\\?\"))
        .unwrap_or(path)
}

/// Validates and resolves an Obsidian note link, preventing path traversal and symlink escapes.
pub fn resolve_note_path(link: &ObsidianLink) -> Result<PathBuf> {
    ensure!(
        link.folder.is_absolute(),
        "Invalid Obsidian note path: vault folder must be absolute."
    );
    ensure!(
        !link.note.is_empty() && !link.note.contains('\0'),
        "Invalid Obsidian note path."
    );
    let rel = Path::new(&link.note);
    ensure!(
        !rel.is_absolute(),
        "Invalid Obsidian note path: note path must be relative to the vault."
    );
    ensure!(
        is_markdown_file(&link.note),
        "Invalid Obsidian note path: linked note must be a .md file."
    );

    let mut clean_rel = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => {
                #[cfg(windows)]
                if part.to_string_lossy().contains(':') {
                    bail!("Invalid Obsidian note path: ':' is not allowed in note names on Windows.");
                }
                clean_rel.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("The Obsidian note path escapes its configured vault folder.");
            }
        }
    }
    ensure!(
        !clean_rel.as_os_str().is_empty(),
        "Invalid Obsidian note path."
    );

    let root = fs::canonicalize(&link.folder)
        .with_context(|| format!("Cannot open Obsidian vault {}", link.folder.display()))?;
    ensure!(
        root.is_dir(),
        "Obsidian vault {} is not a directory.",
        link.folder.display()
    );

    // Walk component-by-component to reject any symlinked intermediate directory or target file.
    let mut cursor = root.clone();
    for comp in clean_rel.components() {
        if let Component::Normal(part) = comp {
            cursor.push(part);
            let meta = fs::symlink_metadata(&cursor).with_context(|| {
                format!(
                    "The linked Obsidian note {} does not exist.",
                    link.note
                )
            })?;
            ensure!(
                !meta.file_type().is_symlink(),
                "The linked Obsidian note resolves through a symbolic link."
            );
        }
    }

    let final_meta = fs::symlink_metadata(&cursor)?;
    ensure!(
        final_meta.file_type().is_file(),
        "The linked Obsidian note is not a regular file."
    );

    let canonical_file = fs::canonicalize(&cursor)
        .with_context(|| format!("Cannot resolve Obsidian note {}", link.note))?;
    ensure!(
        canonical_file.starts_with(&root) && canonical_file != root,
        "The Obsidian note is outside its configured vault folder."
    );
    Ok(canonical_file)
}

fn open_nofollow_read(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .with_context(|| format!("Cannot open {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "The linked Obsidian note is not a file."
    );
    Ok(file)
}

fn open_nofollow_append(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .with_context(|| format!("Cannot open {} for append", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "The linked Obsidian note is not a file."
    );
    Ok(file)
}

/// Extracted context ready for injection into a task's initial prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObsidianPromptContext {
    pub block: String,
    pub truncated: bool,
    pub chars_included: usize,
    pub frontmatter_title: Option<String>,
    pub frontmatter_tags: Vec<String>,
}

/// Reads a linked Obsidian note, parses its YAML frontmatter, and builds the prompt context block
/// capped safely at 6,000 Unicode characters.
pub fn obsidian_prompt_context(
    link: &ObsidianLink,
    now_utc: Option<&str>,
) -> Result<ObsidianPromptContext> {
    let path = resolve_note_path(link)?;
    let file = open_nofollow_read(&path)?;
    let total_size = file.metadata()?.len();

    let mut raw_bytes = Vec::new();
    file.take(MAX_NOTE_READ_BYTES)
        .read_to_end(&mut raw_bytes)
        .with_context(|| format!("Cannot read Obsidian note {}", link.note))?;
    let hit_byte_cap = total_size > raw_bytes.len() as u64;

    let text = String::from_utf8_lossy(&raw_bytes);
    let fm = parse_frontmatter(&text);
    let frontmatter_title = fm.title().map(|t| {
        let (prefix, cut) = truncate_chars(t, FRONTMATTER_TITLE_CHAR_CAP);
        if cut {
            format!("{prefix}…")
        } else {
            prefix.to_owned()
        }
    });
    let mut frontmatter_tags: Vec<String> = Vec::new();
    let mut tags_chars = 0usize;
    let mut tags_truncated = false;
    for tag in fm.tags() {
        let sep = if frontmatter_tags.is_empty() { 0 } else { 2 };
        let rem = FRONTMATTER_TAGS_CHAR_CAP.saturating_sub(tags_chars + sep);
        if rem == 0 {
            tags_truncated = true;
            break;
        }
        let (prefix, cut) = truncate_chars(tag, rem);
        if !prefix.is_empty() {
            tags_chars += sep + prefix.chars().count();
            frontmatter_tags.push(prefix.to_owned());
        }
        if cut {
            tags_truncated = true;
            break;
        }
    }

    // Inject frontmatter metadata concisely if present, followed by body up to 6,000 chars.
    let body_source = if fm.raw.is_some() {
        fm.body
    } else {
        text.as_ref()
    };
    let (prefix, char_cut) = truncate_chars(body_source, CONTEXT_CHAR_CAP);
    let truncated = hit_byte_cap || char_cut;
    let chars_included = prefix.chars().count();

    let stamp = now_utc
        .map(str::to_owned)
        .unwrap_or_else(utc_now_iso);
    let mut block = String::with_capacity(prefix.len() + 320);
    block.push_str(&format!(
        "Obsidian context (linked note {}; read {stamp}):\n",
        link.note.replace('\\', "/")
    ));
    if let Some(title) = &frontmatter_title {
        block.push_str(&format!("Title: {title}\n"));
    }
    if !frontmatter_tags.is_empty() {
        let suffix = if tags_truncated { "…" } else { "" };
        block.push_str(&format!("Tags: {}{suffix}\n", frontmatter_tags.join(", ")));
    }
    block.push_str(prefix);
    if truncated {
        block.push_str(&format!(
            "\n… (cut at {} characters)",
            format_count(CONTEXT_CHAR_CAP)
        ));
    }
    block.push_str(
        "\nWhen this task is finished (if write-back is enabled), Entomatica appends up to 3,000 characters of your last reply to this note, so end with a short summary of what was done.",
    );

    Ok(ObsidianPromptContext {
        block,
        truncated,
        chars_included,
        frontmatter_title,
        frontmatter_tags,
    })
}

/// Creates a new uniquely-named `.md` note in `folder` without overwriting any existing note.
pub fn create_obsidian_note(folder: &Path, title: &str, prompt: &str) -> Result<ObsidianLink> {
    ensure!(
        folder.is_absolute(),
        "Obsidian vault folder must be an absolute path."
    );
    let root = fs::canonicalize(folder)
        .with_context(|| format!("Cannot open Obsidian vault {}", folder.display()))?;
    ensure!(
        root.is_dir(),
        "Obsidian vault {} is not a directory.",
        folder.display()
    );

    let base = sanitize_note_stem(title);
    let heading_title = title.replace(['\r', '\n'], " ");
    let content = format!("# {heading_title}\n\n{prompt}\n");

    for n in 1..=1000u32 {
        let note = if n == 1 {
            format!("{base}.md")
        } else {
            format!("{base} ({n}).md")
        };
        let target = root.join(&note);
        match OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(mut file) => {
                file.write_all(content.as_bytes())
                    .with_context(|| format!("Cannot write {}", target.display()))?;
                return Ok(ObsidianLink { folder: root, note });
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("Cannot create Obsidian note {}", target.display()));
            }
        }
    }
    bail!("Could not find an unused name for the new Obsidian note.")
}

fn sanitize_note_stem(title: &str) -> String {
    let mut cleaned = String::new();
    let mut char_count = 0usize;
    for ch in title.trim().chars() {
        let safe = if matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || (ch as u32) < 0x20
        {
            ' '
        } else {
            ch
        };
        if char_count + 1 > 100 || cleaned.len() + safe.len_utf8() > 200 {
            break;
        }
        cleaned.push(safe);
        char_count += 1;
    }
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c == ' ');
    let mut stem = if trimmed.is_empty() {
        "New note".to_owned()
    } else {
        trimmed.to_owned()
    };
    if is_windows_reserved_name(&stem) {
        stem.insert(0, '_');
    }
    stem
}

pub(crate) fn is_windows_reserved_name(stem: &str) -> bool {
    let head = stem.split('.').next().unwrap_or(stem);
    matches!(
        head.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Appends a concise completion summary section to a linked Obsidian note on Finish/Done.
///
/// Only writes when `write_back_opted_in` is true. Never recreates a missing note and never
/// follows symlinks or writes outside the configured vault root.
pub fn append_obsidian_summary(
    link: &ObsidianLink,
    summary: &CompletionSummary,
    write_back_opted_in: bool,
) -> Result<WriteBackOutcome> {
    if !write_back_opted_in {
        return Ok(WriteBackOutcome::SkippedNotOptedIn);
    }
    let path = resolve_note_path(link)?;
    let mut file = open_nofollow_append(&path)?;
    let section = format!(
        "\n\n## Entomatica result — {}\n\n{}\n",
        summary.timestamp_utc,
        format_completion_comment(summary)
    );
    file.write_all(section.as_bytes())
        .with_context(|| format!("Cannot append result to Obsidian note {}", link.note))?;
    Ok(WriteBackOutcome::Written)
}

// =================================================================================================
// F64: Asana Context Store
// =================================================================================================

/// In-memory Asana personal access token. Never printed, logged, serialized, or placed on argv.
#[derive(Clone)]
pub struct AsanaToken(String);

impl AsanaToken {
    /// Wraps a non-empty token after rejecting control characters that could inject headers.
    pub fn new(raw: impl Into<String>) -> Result<Self> {
        let trimmed = raw.into().trim().to_owned();
        ensure!(
            !trimmed.is_empty(),
            "No Asana token. Store ASANA_TOKEN in Windows Credential Manager (secret get ASANA_TOKEN) or set the ASANA_PAT environment variable."
        );
        ensure!(
            !trimmed.bytes().any(|b| b < 0x20 || b == 0x7f),
            "Invalid Asana token: control characters are not allowed."
        );
        Ok(Self(trimmed))
    }

    fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AsanaToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AsanaToken([REDACTED])")
    }
}

impl fmt::Display for AsanaToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Where an Asana token may be read from at runtime (never from `.entomatica` or git).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenSource {
    /// Read from an environment variable fallback (typically `"ASANA_PAT"`).
    Env(String),
    /// Run a credential program (e.g. `secret get ASANA_TOKEN` for Windows Credential Manager)
    /// with `CREATE_NO_WINDOW` and read the token from stdout.
    Command { program: PathBuf, args: Vec<String> },
}

impl TokenSource {
    /// Standard environment-variable fallback source (`ASANA_PAT`).
    pub fn default_env() -> Self {
        Self::Env("ASANA_PAT".to_owned())
    }

    /// Standard `secret get <name>` Windows Credential Manager command source (typically `"ASANA_TOKEN"`).
    pub fn secret_get(name: impl Into<String>) -> Self {
        Self::Command {
            program: PathBuf::from("secret"),
            args: vec!["get".to_owned(), name.into()],
        }
    }
}

/// Resolves an Asana token from the given ordered sources (env vars and/or credential commands).
pub fn resolve_asana_token(sources: &[TokenSource]) -> Result<AsanaToken> {
    let mut errors = Vec::new();
    for source in sources {
        match source {
            TokenSource::Env(var) => {
                if let Ok(val) = env::var(var) {
                    if !val.trim().is_empty() {
                        return AsanaToken::new(val);
                    }
                }
            }
            TokenSource::Command {
                program: prog,
                args,
            } => {
                let resolved = match program::find(prog.as_os_str()) {
                    Ok(p) => p,
                    Err(err) => {
                        errors.push(format!("{}: {err:#}", prog.display()));
                        continue;
                    }
                };
                let (exe, full_args) = match program::line(&resolved, args) {
                    Ok(pair) => pair,
                    Err(err) => {
                        errors.push(format!("{}: {err:#}", prog.display()));
                        continue;
                    }
                };
                let mut cmd = Command::new(&exe);
                program::windowless(&mut cmd)
                    .args(&full_args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let (status, timed_out, stdout_bytes, stdout_capped, _, _) =
                    match run_command_with_timeout_capped(
                        &mut cmd,
                        None,
                        Duration::from_secs(CREDENTIAL_CMD_TIMEOUT_SECS),
                        MAX_CREDENTIAL_STDOUT_BYTES,
                        4 * 1024,
                    ) {
                        Ok(res) => res,
                        Err(err) => {
                            errors.push(format!("{}: {err:#}", prog.display()));
                            continue;
                        }
                    };
                if timed_out {
                    errors.push(format!(
                        "{} timed out after {CREDENTIAL_CMD_TIMEOUT_SECS}s",
                        prog.display()
                    ));
                    continue;
                }
                if stdout_capped {
                    errors.push(format!(
                        "{} output exceeded {MAX_CREDENTIAL_STDOUT_BYTES} bytes",
                        prog.display()
                    ));
                    continue;
                }
                if status.is_some_and(|s| s.success()) {
                    let text = String::from_utf8_lossy(&stdout_bytes);
                    if !text.trim().is_empty() {
                        return AsanaToken::new(text.into_owned());
                    }
                    errors.push(format!("{} returned an empty token", prog.display()));
                } else {
                    let code = status
                        .and_then(|s| s.code())
                        .map_or_else(|| "stopped".to_owned(), |c| format!("exit {c}"));
                    errors.push(format!("{} failed ({code})", prog.display()));
                }
            }
        }
    }
    let detail = if errors.is_empty() {
        String::new()
    } else {
        format!(" ({})", errors.join("; "))
    };
    bail!("No Asana token found in environment or credential command{detail}. Store ASANA_TOKEN in Windows Credential Manager (secret get ASANA_TOKEN) or set the ASANA_PAT environment variable.")
}

/// Basic Asana entity (workspace or project).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AsanaEntity {
    pub gid: String,
    pub name: String,
}

/// Summary of an Asana task returned when listing open tasks or creating a task.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AsanaTaskSummary {
    pub gid: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Paginated list result from Asana with explicit truncation warning.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AsanaList<T> {
    pub items: Vec<T>,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Full details of an Asana task used to render prompt context.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AsanaTaskDetail {
    pub gid: String,
    pub name: String,
    pub notes: String,
    pub url: Option<String>,
    pub completed: bool,
    pub due_on: Option<String>,
    pub assignee: Option<String>,
}

/// One comment story on an Asana task.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AsanaComment {
    pub author: Option<String>,
    pub created_at: String,
    pub text: String,
}

/// Formatted Asana task context ready for prompt injection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsanaPromptContext {
    pub block: String,
    pub description_truncated: bool,
    pub stories_truncated: bool,
    pub comments_included: usize,
    pub comments_omitted: usize,
}

/// Extracts a numeric project GID from a raw GID or an Asana web URL.
pub fn parse_project_gid(input: &str) -> Option<String> {
    let s = input.trim();
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        return Some(s.to_owned());
    }
    for marker in ["/project/", "app.asana.com/0/"] {
        if let Some(pos) = s.find(marker) {
            let after = &s[pos + marker.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return Some(digits);
            }
        }
    }
    None
}

/// Formats an Asana task and its comments into the prompt context block.
pub fn format_asana_context(
    task: &AsanaTaskDetail,
    comments: &[AsanaComment],
    stories_truncated: bool,
    now_utc: Option<&str>,
) -> AsanaPromptContext {
    let stamp = now_utc
        .map(str::to_owned)
        .unwrap_or_else(utc_now_iso);
    let readable_stamp = if stamp.len() >= 16 && stamp.as_bytes().get(10) == Some(&b'T') {
        format!("{} {} UTC", &stamp[..10], &stamp[11..16])
    } else {
        stamp
    };

    let notes = task.notes.trim();
    let (notes_prefix, description_truncated) = truncate_chars(notes, CONTEXT_CHAR_CAP);
    let shown_start = comments.len().saturating_sub(ASANA_MAX_COMMENTS);
    let shown = &comments[shown_start..];
    let older = shown_start;

    let mut lines = Vec::new();
    lines.push(format!(
        "Asana context (added by Entomatica from the linked Asana task, read {readable_stamp})"
    ));
    let url_part = task
        .url
        .as_deref()
        .filter(|u| !u.is_empty())
        .map(|u| format!(" ({u})"))
        .unwrap_or_default();
    lines.push(format!("Task: {}{url_part}", task.name));
    if task.completed {
        lines.push("Status: completed in Asana".to_owned());
    }
    if let Some(due) = task.due_on.as_deref().filter(|d| !d.is_empty()) {
        lines.push(format!("Due: {due}"));
    }
    if let Some(assignee) = task.assignee.as_deref().filter(|a| !a.is_empty()) {
        lines.push(format!("Assignee: {assignee}"));
    }
    lines.push("Description:".to_owned());
    if notes.is_empty() {
        lines.push("(none)".to_owned());
    } else if description_truncated {
        lines.push(format!(
            "{notes_prefix}… (cut at {} characters)",
            format_count(CONTEXT_CHAR_CAP)
        ));
    } else {
        lines.push(notes_prefix.to_owned());
    }

    if !shown.is_empty() {
        let older_note = if older > 0 {
            format!(" ({older} older not shown)")
        } else {
            String::new()
        };
        let more_note = if stories_truncated {
            " (the task has more history than was read; comments shown are from the oldest pages read)"
        } else {
            ""
        };
        lines.push(format!(
            "Latest comments, oldest first{older_note}{more_note}:"
        ));
        for c in shown {
            let who = c
                .author
                .as_deref()
                .filter(|a| !a.is_empty())
                .unwrap_or("someone");
            let date: String = c.created_at.chars().take(10).collect();
            let trimmed = c.text.trim();
            let (c_prefix, c_cut) = truncate_chars(trimmed, ASANA_COMMENT_CHAR_CAP);
            let body = if c_cut {
                format!(
                    "{c_prefix}… (cut at {} characters)",
                    format_count(ASANA_COMMENT_CHAR_CAP)
                )
            } else {
                c_prefix.to_owned()
            };
            lines.push(format!("- {who}, {date}: {body}"));
        }
    }
    lines.push(
        "When this task is finished (if write-back is enabled), Entomatica adds a comment with your last reply to that Asana task, so end with a short summary of what was done."
            .to_owned(),
    );

    AsanaPromptContext {
        block: lines.join("\n"),
        description_truncated,
        stories_truncated,
        comments_included: shown.len(),
        comments_omitted: older,
    }
}

/// Lean Asana API client backed by full-path `curl` (`curl.exe` on Windows) with `--config -`.
pub struct AsanaClient {
    token: AsanaToken,
    curl_path: PathBuf,
    timeout_secs: u64,
}

impl AsanaClient {
    /// Creates an Asana client using the system `curl` executable found via `program::find`.
    pub fn new(token: AsanaToken) -> Result<Self> {
        let name = if cfg!(windows) { "curl.exe" } else { "curl" };
        let curl_path = program::find(OsStr::new(name))
            .with_context(|| format!("Asana requires {name} on PATH"))?;
        Ok(Self {
            token,
            curl_path,
            timeout_secs: ASANA_DEFAULT_TIMEOUT_SECS,
        })
    }

    /// Creates an Asana client using an explicit full-path `curl` executable (useful for tests).
    pub fn with_curl(token: AsanaToken, curl_path: PathBuf) -> Result<Self> {
        let resolved = program::find(curl_path.as_os_str())?;
        Ok(Self {
            token,
            curl_path: resolved,
            timeout_secs: ASANA_DEFAULT_TIMEOUT_SECS,
        })
    }

    /// Sets the per-request curl timeout in seconds (clamped to `1..=300`).
    pub fn with_timeout(mut self, seconds: u64) -> Self {
        self.timeout_secs = seconds.clamp(1, 300);
        self
    }

    fn call(&self, method: &str, path_and_query: &str, data: Option<&Value>) -> Result<Value> {
        ensure!(
            path_and_query.starts_with('/'),
            "Asana API path must start with '/'"
        );
        let url = format!("{ASANA_API_BASE}{path_and_query}");

        // Build curl config passed exclusively over stdin (`--config -`) so neither the Bearer
        // token nor request payloads ever appear on the process command line or on disk.
        let mut config = String::with_capacity(256);
        config.push_str(&format!("url = {}\n", curl_quote(&url)));
        config.push_str(&format!("request = {}\n", curl_quote(method)));
        config.push_str(&format!(
            "header = {}\n",
            curl_quote(&format!("Authorization: Bearer {}", self.token.expose()))
        ));
        config.push_str("header = \"Accept: application/json\"\n");
        if let Some(payload) = data {
            let body = serde_json::to_string(&json!({ "data": payload }))?;
            config.push_str("header = \"Content-Type: application/json\"\n");
            config.push_str(&format!("data-raw = {}\n", curl_quote(&body)));
        }

        let mut cmd = Command::new(&self.curl_path);
        program::windowless(&mut cmd)
            .args([
                "-q",
                "--silent",
                "--show-error",
                "--proto",
                "=https",
                "--max-redirs",
                "0",
                "--max-time",
                &self.timeout_secs.to_string(),
                "--config",
                "-",
                "--write-out",
                "\n%{http_code}",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let (status, timed_out, stdout_bytes, stdout_capped, stderr_bytes, stderr_capped) =
            run_command_with_timeout_capped(
                &mut cmd,
                Some(config.into_bytes()),
                Duration::from_secs(self.timeout_secs.saturating_add(5)),
                MAX_CURL_STDOUT_BYTES,
                MAX_CURL_STDERR_BYTES,
            )
            .with_context(|| format!("Failed to run {}", self.curl_path.display()))?;

        if timed_out {
            bail!(
                "Asana curl request timed out after {} seconds.",
                self.timeout_secs
            );
        }

        let stderr_raw = String::from_utf8_lossy(&stderr_bytes);
        let mut stderr = redact_secret(stderr_raw.trim(), self.token.expose());
        if stderr_capped {
            stderr.push_str("… (truncated)");
        }
        if !status.is_some_and(|s| s.success()) {
            let code = status
                .and_then(|s| s.code())
                .map_or_else(|| "stopped".to_owned(), |c| format!("exit {c}"));
            let detail = if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            };
            bail!("Asana curl request failed ({code}){detail}");
        }
        if stdout_capped {
            bail!(
                "Asana response exceeded the {} byte safety limit.",
                format_count(MAX_CURL_STDOUT_BYTES as usize)
            );
        }

        let stdout = String::from_utf8_lossy(&stdout_bytes);
        let trimmed = stdout.trim_end_matches(['\r', '\n']);
        let (body_str, code_str) = match trimmed.rsplit_once('\n') {
            Some((b, c)) => (b, c.trim()),
            None => ("", trimmed.trim()),
        };
        let status: u16 = code_str.parse().with_context(|| {
            format!(
                "Could not parse HTTP status from curl response{}",
                if stderr.is_empty() {
                    String::new()
                } else {
                    format!(" ({stderr})")
                }
            )
        })?;

        if (300..400).contains(&status) {
            bail!("Asana returned redirect {status}; redirects are refused so the token is not forwarded.");
        }

        let parsed: Value = serde_json::from_str(body_str).unwrap_or_else(|_| json!({}));
        if !(200..300).contains(&status) {
            let why = parsed["errors"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|e| e["message"].as_str())
                        .filter(|m| !m.is_empty())
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .unwrap_or_default();
            let safe_why = redact_secret(&why, self.token.expose());
            if safe_why.is_empty() {
                bail!("Asana answered {status}.");
            }
            bail!("Asana answered {status}: {safe_why}.");
        }
        Ok(parsed)
    }

    fn list_paginated(&self, path_and_query: &str) -> Result<(Vec<Value>, bool)> {
        let mut items = Vec::new();
        let mut offset: Option<String> = None;
        for _ in 0..ASANA_MAX_PAGES {
            let sep = if path_and_query.contains('?') { '&' } else { '?' };
            let page_path = match &offset {
                Some(tok) => format!(
                    "{path_and_query}{sep}limit={ASANA_PAGE_LIMIT}&offset={}",
                    percent_encode(tok)
                ),
                None => format!("{path_and_query}{sep}limit={ASANA_PAGE_LIMIT}"),
            };
            let body = self.call("GET", &page_path, None)?;
            if let Some(arr) = body["data"].as_array() {
                items.extend(arr.iter().cloned());
            }
            offset = body["next_page"]["offset"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if offset.is_none() {
                return Ok((items, false));
            }
        }
        Ok((items, true))
    }

    /// Lists Asana workspaces visible to the configured token.
    pub fn workspaces(&self) -> Result<AsanaList<AsanaEntity>> {
        let (raw, truncated) = self.list_paginated("/workspaces?opt_fields=name")?;
        let items = raw
            .into_iter()
            .filter_map(|v| {
                Some(AsanaEntity {
                    gid: v["gid"].as_str()?.to_owned(),
                    name: v["name"].as_str().unwrap_or_default().to_owned(),
                })
            })
            .collect();
        Ok(AsanaList {
            items,
            truncated,
            warning: truncated.then(|| {
                format!(
                    "Asana workspace list truncated after {} pages ({} items per page).",
                    ASANA_MAX_PAGES, ASANA_PAGE_LIMIT
                )
            }),
        })
    }

    /// Lists non-archived projects in an Asana workspace, sorted by name.
    pub fn projects(&self, workspace_gid: &str) -> Result<AsanaList<AsanaEntity>> {
        validate_gid(workspace_gid, "workspace")?;
        let (raw, truncated) = self.list_paginated(&format!(
            "/projects?workspace={}&archived=false&opt_fields=name",
            percent_encode(workspace_gid)
        ))?;
        let mut items: Vec<AsanaEntity> = raw
            .into_iter()
            .filter_map(|v| {
                Some(AsanaEntity {
                    gid: v["gid"].as_str()?.to_owned(),
                    name: v["name"].as_str().unwrap_or_default().to_owned(),
                })
            })
            .collect();
        items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(AsanaList {
            items,
            truncated,
            warning: truncated.then(|| {
                format!(
                    "Asana project list truncated after {} pages ({} items per page).",
                    ASANA_MAX_PAGES, ASANA_PAGE_LIMIT
                )
            }),
        })
    }

    /// Fetches the name of one Asana project.
    pub fn project_name(&self, project_gid: &str) -> Result<String> {
        validate_gid(project_gid, "project")?;
        let body = self.call(
            "GET",
            &format!("/projects/{}?opt_fields=name", percent_encode(project_gid)),
            None,
        )?;
        Ok(body["data"]["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(project_gid)
            .to_owned())
    }

    /// Lists open tasks in an Asana project.
    pub fn open_tasks(&self, project_gid: &str) -> Result<AsanaList<AsanaTaskSummary>> {
        validate_gid(project_gid, "project")?;
        let (raw, truncated) = self.list_paginated(&format!(
            "/projects/{}/tasks?completed_since=now&opt_fields=name,permalink_url",
            percent_encode(project_gid)
        ))?;
        let items = raw
            .into_iter()
            .filter_map(|v| {
                let name = v["name"].as_str()?.trim();
                if name.is_empty() {
                    return None;
                }
                Some(AsanaTaskSummary {
                    gid: v["gid"].as_str()?.to_owned(),
                    name: name.to_owned(),
                    url: v["permalink_url"].as_str().map(str::to_owned),
                })
            })
            .collect();
        Ok(AsanaList {
            items,
            truncated,
            warning: truncated.then(|| {
                format!(
                    "Asana open task list truncated after {} pages ({} items per page).",
                    ASANA_MAX_PAGES, ASANA_PAGE_LIMIT
                )
            }),
        })
    }

    /// Fetches a task's description and recent comment stories and formats the prompt context block.
    pub fn task_context(
        &self,
        task_gid: &str,
        now_utc: Option<&str>,
    ) -> Result<AsanaPromptContext> {
        validate_gid(task_gid, "task")?;
        let enc = percent_encode(task_gid);
        let task_body = self.call(
            "GET",
            &format!(
                "/tasks/{enc}?opt_fields=name,notes,permalink_url,completed,due_on,assignee.name"
            ),
            None,
        )?;
        let data = &task_body["data"];
        let detail = AsanaTaskDetail {
            gid: data["gid"].as_str().unwrap_or(task_gid).to_owned(),
            name: data["name"].as_str().unwrap_or_default().to_owned(),
            notes: data["notes"].as_str().unwrap_or_default().to_owned(),
            url: data["permalink_url"].as_str().map(str::to_owned),
            completed: data["completed"].as_bool().unwrap_or(false),
            due_on: data["due_on"].as_str().map(str::to_owned),
            assignee: data["assignee"]["name"].as_str().map(str::to_owned),
        };

        let (stories, stories_truncated) = self.list_paginated(&format!(
            "/tasks/{enc}/stories?opt_fields=type,text,created_at,created_by.name"
        ))?;
        let comments: Vec<AsanaComment> = stories
            .into_iter()
            .filter(|s| s["type"].as_str() == Some("comment"))
            .map(|s| AsanaComment {
                author: s["created_by"]["name"].as_str().map(str::to_owned),
                created_at: s["created_at"].as_str().unwrap_or_default().to_owned(),
                text: s["text"].as_str().unwrap_or_default().to_owned(),
            })
            .collect();

        Ok(format_asana_context(
            &detail,
            &comments,
            stories_truncated,
            now_utc,
        ))
    }

    /// Creates a new task inside an Asana project.
    pub fn create_task(
        &self,
        project_gid: &str,
        name: &str,
        notes: &str,
    ) -> Result<AsanaTaskSummary> {
        validate_gid(project_gid, "project")?;
        ensure!(!name.trim().is_empty(), "Asana task name cannot be empty.");
        let body = self.call(
            "POST",
            "/tasks?opt_fields=name,permalink_url",
            Some(&json!({
                "name": name,
                "notes": notes,
                "projects": [project_gid],
            })),
        )?;
        let t = &body["data"];
        Ok(AsanaTaskSummary {
            gid: t["gid"]
                .as_str()
                .context("Asana returned a task without a gid")?
                .to_owned(),
            name: t["name"].as_str().unwrap_or(name).to_owned(),
            url: t["permalink_url"].as_str().map(str::to_owned),
        })
    }

    /// Posts a concise completion comment to a linked Asana task when opted in.
    pub fn post_completion_note(
        &self,
        task_gid: &str,
        summary: &CompletionSummary,
        write_back_opted_in: bool,
    ) -> Result<WriteBackOutcome> {
        if !write_back_opted_in {
            return Ok(WriteBackOutcome::SkippedNotOptedIn);
        }
        validate_gid(task_gid, "task")?;
        let text = format_completion_comment(summary);
        self.call(
            "POST",
            &format!("/tasks/{}/stories", percent_encode(task_gid)),
            Some(&json!({ "text": text })),
        )?;
        Ok(WriteBackOutcome::Written)
    }
}

fn validate_gid(gid: &str, what: &str) -> Result<()> {
    ensure!(
        !gid.is_empty() && gid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
        "Invalid Asana {what} gid."
    );
    Ok(())
}

/// Quotes a string value for a `curl --config -` directive.
fn curl_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// RFC 3986 percent-encoding for URL path segments and query parameter values.
fn percent_encode(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Reads at most `cap` bytes from `reader`, draining any excess so the child never blocks on pipes.
fn read_capped(mut reader: impl Read, cap: u64) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let _ = (&mut reader).take(cap.saturating_add(1)).read_to_end(&mut buf);
    let capped = buf.len() as u64 > cap;
    if capped {
        buf.truncate(cap as usize);
        let mut sink = [0u8; 4096];
        while matches!(reader.read(&mut sink), Ok(n) if n > 0) {}
    }
    (buf, capped)
}

fn run_command_with_timeout_capped(
    cmd: &mut Command,
    stdin_bytes: Option<Vec<u8>>,
    timeout: Duration,
    max_stdout: u64,
    max_stderr: u64,
) -> Result<(Option<std::process::ExitStatus>, bool, Vec<u8>, bool, Vec<u8>, bool)> {
    let mut child = cmd.spawn()?;
    let writer = if let Some(bytes) = stdin_bytes {
        child.stdin.take().map(|mut stdin| {
            thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
                let _ = stdin.flush();
            })
        })
    } else {
        None
    };
    let out_reader = child
        .stdout
        .take()
        .map(|out| thread::spawn(move || read_capped(out, max_stdout)));
    let err_reader = child
        .stderr
        .take()
        .map(|err| thread::spawn(move || read_capped(err, max_stderr)));

    let deadline = Instant::now() + timeout;
    let (status, timed_out) = loop {
        if let Some(st) = child.try_wait()? {
            break (Some(st), false);
        }
        if Instant::now() >= deadline {
            let _ = program::end_patiently(&mut child, Duration::from_secs(2));
            break (None, true);
        }
        thread::sleep(Duration::from_millis(20));
    };

    if let Some(h) = writer {
        let _ = h.join();
    }
    let (stdout, stdout_capped) = out_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let (stderr, stderr_capped) = err_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    Ok((status, timed_out, stdout, stdout_capped, stderr, stderr_capped))
}

/// Strips any accidental occurrence of the token from error messages.
fn redact_secret(text: &str, token: &str) -> String {
    if token.is_empty() {
        return text.to_owned();
    }
    text.replace(token, "[REDACTED]")
}
