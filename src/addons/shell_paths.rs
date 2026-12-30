//! Pure, cross-platform static resource-touch extraction for Add-on Protocol v2.
//!
//! Extracts local file/directory/URL/search/MCP/instruction resource touches from shell commands,
//! structured tool inputs, and session transcripts without running external commands, probing UNC
//! network shares, or following unsafe symlinks.
//!
//! Adapted in Rust from the Spatial Monitor 3D add-on (`lib/shell-paths.js`, `lib/arg-paths.js`,
//! and `lib/session-facts.js` at revision `98a8697`, GNU GPL version 3).
//! Changes: rewritten in pure Rust with zero external dependencies, strict bounded budgets,
//! Windows+Linux cross-platform lexical/disk resolution, and typed `ResourceTouch` outputs for
//! Entomatica's multi-add-on motherboard.

use crate::util::{fsx, path as upath};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

const MAX_COMMAND_BYTES: usize = 16 * 1024;
const MAX_ITEMS: usize = 600;
const MAX_WORD_BYTES: usize = 1024;
const MAX_ARGS: usize = 24;
const MAX_LOOSE: usize = 8;
const MAX_STATS: usize = 240;
const MAX_TOUCHES: usize = 12;
const MAX_DEPTH: usize = 3;
const MAX_HOPS: usize = 8;
const MAX_VARS: usize = 64;
const MAX_VAR_VALUES: usize = 12;
const MAX_ARG_VALUES: usize = 64;
const MAX_ARG_FOUND: usize = 8;
const MAX_ARG_DEPTH: usize = 2;
const MAX_PATH_BYTES: usize = 4096;
const MAX_URL_BYTES: usize = 2048;
const MAX_INSTRUCTIONS: usize = 64;
const INSTRUCTION_WINDOW_BYTES: usize = 2 * 1024 * 1024;
const GROK_CONTEXT_MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ResourceTouch {
    /// `"file" | "dir" | "url" | "search" | "mcp-resource" | "instruction"`
    pub kind: &'static str,
    /// `"read" | "write" | "search" | "call" | "unknown"`
    pub op: &'static str,
    /// Workspace-relative or `"~/..."` display path, or URL/query/scheme
    pub target: String,
    /// Absolute local path for file/dir/instruction
    pub abs_path: Option<String>,
    pub outside_workspace: bool,
    /// Optional MCP server name when `kind == "mcp-resource"`
    pub server: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellMode {
    Posix,
    PowerShell,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiskKind {
    File,
    Dir,
}

impl DiskKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Dir => "dir",
        }
    }
}

#[derive(Clone)]
struct DiskEntry {
    at: PathBuf,
    kind: Option<DiskKind>,
}

#[derive(Clone)]
struct Word {
    w: String,
    q: bool,
    q0: bool,
    dyn_val: bool,
    lit: bool,
    call: bool,
}

impl Word {
    fn new(call: bool) -> Self {
        Self {
            w: String::new(),
            q: false,
            q0: false,
            dyn_val: false,
            lit: false,
            call,
        }
    }
}

#[derive(Clone)]
enum LexItem {
    Word(Word),
    Redir(RedirKind),
    Sep { pipe: bool, plain: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RedirKind {
    Read,
    Write,
    Text,
}

#[derive(Clone, Copy)]
struct CmdSpec {
    op: &'static str,
    dir_op: Option<&'static str>,
    pattern: bool,
    certain: bool,
    in_place: bool,
    kind_guess: Option<DiskKind>,
    gone: bool,
    dest: bool,
    rename: bool,
    item_type: bool,
    max: Option<usize>,
    value_flags: &'static [&'static str],
}

impl CmdSpec {
    const fn read() -> Self {
        Self {
            op: "read",
            dir_op: None,
            pattern: false,
            certain: false,
            in_place: false,
            kind_guess: None,
            gone: false,
            dest: false,
            rename: false,
            item_type: false,
            max: None,
            value_flags: &[],
        }
    }
}

fn op_rank(op: &str) -> u8 {
    match op {
        "write" => 2,
        "read" | "search" => 1,
        _ => 0,
    }
}

fn is_wrapper(name: &str) -> bool {
    matches!(
        name,
        "sudo"
            | "doas"
            | "env"
            | "time"
            | "nohup"
            | "command"
            | "exec"
            | "builtin"
            | "xargs"
            | "nice"
            | "timeout"
            | "do"
            | "then"
            | "else"
            | "elif"
            | "if"
            | "while"
            | "until"
            | "!"
    )
}

fn is_text_cmd(name: &str) -> bool {
    matches!(
        name,
        "echo"
            | "printf"
            | "write-output"
            | "write-host"
            | "write-error"
            | "write-warning"
            | "write-verbose"
            | "export"
            | "set"
            | "unset"
            | "alias"
            | "sleep"
            | "start-sleep"
            | "exit"
            | "return"
            | "basename"
            | "dirname"
    )
}

fn is_cd_cmd(name: &str) -> bool {
    matches!(
        name,
        "cd" | "chdir" | "pushd" | "set-location" | "sl" | "push-location"
    )
}

fn shell_mode_of(name: &str) -> Option<ShellMode> {
    match name {
        "bash" | "sh" | "zsh" | "dash" | "ksh" => Some(ShellMode::Posix),
        "pwsh" | "powershell" | "cmd" => Some(ShellMode::PowerShell),
        _ => None,
    }
}

fn is_interpreter(name: &str) -> bool {
    matches!(
        name,
        "node"
            | "nodejs"
            | "deno"
            | "bun"
            | "python"
            | "python3"
            | "py"
            | "ruby"
            | "perl"
            | "php"
            | "tsx"
            | "ts-node"
    )
}

fn is_path_param(flag: &str) -> bool {
    matches!(
        flag,
        "-path" | "-literalpath" | "-filepath" | "-pspath" | "-inputfile"
    )
}

fn is_dest_param(flag: &str) -> bool {
    matches!(flag, "-destination" | "-outfile" | "-destinationpath")
}

fn is_out_flag(flag: &str) -> bool {
    matches!(
        flag,
        "-o" | "--output" | "--out" | "--outfile" | "--out-file" | "--output-file"
    )
}

fn is_value_param(flag: &str) -> bool {
    matches!(
        flag,
        "-pattern"
            | "-value"
            | "-filter"
            | "-include"
            | "-exclude"
            | "-encoding"
            | "-itemtype"
            | "-type"
            | "-name"
            | "-first"
            | "-last"
            | "-tail"
            | "-head"
            | "-totalcount"
            | "-skip"
            | "-depth"
            | "-property"
            | "-expandproperty"
            | "-erroraction"
            | "-ea"
            | "-delimiter"
            | "-variable"
            | "-argumentlist"
            | "-args"
            | "-uri"
            | "-method"
            | "-headers"
            | "-body"
            | "-contenttype"
            | "-credential"
            | "-replace"
            | "-match"
            | "-notmatch"
            | "-eq"
            | "-ne"
            | "-like"
            | "-notlike"
            | "-gt"
            | "-lt"
            | "-ge"
            | "-le"
            | "-join"
            | "-split"
            | "-and"
            | "-or"
            | "-in"
            | "-notin"
            | "-contains"
            | "-is"
            | "-as"
    )
}

fn cmd_spec(name: &str) -> Option<CmdSpec> {
    match name {
        "cat" | "bat" | "less" | "more" | "head" | "tail" | "wc" | "file" | "stat" | "type"
        | "get-content" | "gc" | "get-item" | "gi" | "test-path" | "resolve-path"
        | "get-filehash" | "sort" | "uniq" | "cut" | "diff" | "cmp" | "md5sum" | "sha1sum"
        | "sha256sum" | "strings" | "xxd" | "hexdump" | "od" | "nl" | "tac" | "source" | "."
        | "import-csv" | "get-acl" | "code" | "open" | "xdg-open" | "start" | "invoke-item"
        | "ii" | "ls" | "ll" | "dir" | "tree" | "du" | "get-childitem" | "gci" | "test" | "["
        | "[[" => Some(CmdSpec::read()),
        "find" | "fd" => Some(CmdSpec {
            dir_op: Some("search"),
            ..CmdSpec::read()
        }),
        "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" | "awk" | "gawk" | "jq" | "yq"
        | "findstr" | "select-string" | "sls" => Some(CmdSpec {
            dir_op: Some("search"),
            pattern: true,
            ..CmdSpec::read()
        }),
        "sed" => Some(CmdSpec {
            dir_op: Some("search"),
            pattern: true,
            in_place: true,
            ..CmdSpec::read()
        }),
        "touch" | "tee" => Some(CmdSpec {
            op: "write",
            certain: true,
            value_flags: &["-d", "-t", "-r", "--date", "--reference"],
            ..CmdSpec::read()
        }),
        "set-content" | "add-content" | "out-file" | "tee-object" | "clear-content" => {
            Some(CmdSpec {
                op: "write",
                certain: true,
                max: Some(1),
                ..CmdSpec::read()
            })
        }
        "new-item" | "ni" => Some(CmdSpec {
            op: "write",
            certain: true,
            max: Some(1),
            item_type: true,
            ..CmdSpec::read()
        }),
        "mkdir" | "md" => Some(CmdSpec {
            op: "write",
            certain: true,
            kind_guess: Some(DiskKind::Dir),
            value_flags: &["-m", "--mode"],
            ..CmdSpec::read()
        }),
        "rm" | "del" | "erase" | "remove-item" | "ri" | "unlink" => Some(CmdSpec {
            op: "write",
            certain: true,
            gone: true,
            ..CmdSpec::read()
        }),
        "rmdir" | "rd" => Some(CmdSpec {
            op: "write",
            certain: true,
            kind_guess: Some(DiskKind::Dir),
            ..CmdSpec::read()
        }),
        "chmod" | "chown" | "chgrp" | "truncate" | "dos2unix" | "unix2dos" => Some(CmdSpec {
            op: "write",
            ..CmdSpec::read()
        }),
        "cp" | "copy" | "copy-item" | "cpi" | "ln" => Some(CmdSpec {
            op: "read",
            dest: true,
            ..CmdSpec::read()
        }),
        "mv" | "move" | "move-item" | "mi" => Some(CmdSpec {
            op: "write",
            certain: true,
            dest: true,
            ..CmdSpec::read()
        }),
        "ren" | "rename" | "rename-item" | "rni" => Some(CmdSpec {
            op: "write",
            certain: true,
            dest: true,
            rename: true,
            ..CmdSpec::read()
        }),
        _ => None,
    }
}

fn is_git_write(sub: &str) -> bool {
    matches!(
        sub,
        "checkout" | "restore" | "clean" | "apply" | "stash" | "reset" | "revert" | "rm" | "mv"
    )
}

fn is_git_read(sub: &str) -> bool {
    matches!(
        sub,
        "add" | "diff" | "log" | "show" | "blame" | "status" | "grep" | "ls-files" | "commit"
            | "cat-file"
    )
}

const GIT_VALUE_FLAGS: &[&str] = &[
    "-m",
    "--message",
    "-b",
    "--author",
    "--date",
    "--grep",
    "--since",
    "--until",
    "--format",
    "--pretty",
];

// ---------- Local disk lookup (strictly bounded, zero UNC probes) ----------

fn is_local_abs_path(p: &Path) -> bool {
    let raw = p.to_string_lossy();
    if raw.is_empty() || raw.len() > MAX_PATH_BYTES || raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    if upath::is_unc_path(p) {
        return false;
    }
    p.is_absolute()
}

fn is_fs_root(p: &Path) -> bool {
    p.parent().is_none() || p.parent() == Some(p)
}

fn is_host_device_or_pseudo(raw: &str) -> bool {
    if cfg!(windows) {
        let last = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
        if upath::is_windows_reserved_name(last) {
            return true;
        }
    } else if raw == "/dev"
        || raw.starts_with("/dev/")
        || raw == "/proc"
        || raw.starts_with("/proc/")
        || raw == "/sys"
        || raw.starts_with("/sys/")
    {
        return true;
    }
    false
}

struct DiskProbe {
    cache: HashMap<PathBuf, Option<DiskEntry>>,
    stats: usize,
}

impl DiskProbe {
    fn new() -> Self {
        Self {
            cache: HashMap::new(),
            stats: 0,
        }
    }

    fn entry(&mut self, p: &Path, hop: usize) -> Option<DiskEntry> {
        let lex = upath::normalize_lexical(&upath::strip_verbatim(p));
        if !is_local_abs_path(&lex) {
            return None;
        }
        if let Some(cached) = self.cache.get(&lex) {
            return cached.clone();
        }
        let mut found = None;
        let at_opt = match lex.parent() {
            Some(parent) if parent != lex => {
                self.entry(parent, hop).and_then(|up| {
                    if up.kind == Some(DiskKind::Dir) {
                        lex.file_name().map(|name| up.at.join(name))
                    } else {
                        None
                    }
                })
            }
            _ => Some(lex.clone()),
        };

        if let Some(at) = at_opt {
            if self.stats < MAX_STATS {
                self.stats += 1;
                if let Ok(meta) = fs::symlink_metadata(&at) {
                    if meta.file_type().is_symlink() {
                        if hop < MAX_HOPS {
                            if let Ok(link) = fs::read_link(&at) {
                                let clean = upath::strip_verbatim(&link);
                                let resolved = if clean.is_absolute() {
                                    upath::normalize_lexical(&clean)
                                } else {
                                    upath::normalize_lexical(
                                        &at.parent().unwrap_or(Path::new("")).join(clean),
                                    )
                                };
                                if is_local_abs_path(&resolved) {
                                    found = self.entry(&resolved, hop + 1);
                                }
                            }
                        }
                    } else {
                        let kind = if meta.is_dir() {
                            Some(DiskKind::Dir)
                        } else if meta.is_file() {
                            Some(DiskKind::File)
                        } else {
                            None
                        };
                        found = Some(DiskEntry { at, kind });
                    }
                }
            }
        }
        self.cache.insert(lex, found.clone());
        found
    }

    fn kind_at(&mut self, p: &Path) -> Option<DiskKind> {
        self.entry(p, 0).and_then(|e| e.kind)
    }

    fn has_folder(&mut self, p: &Path, climb: usize) -> bool {
        let mut cur = match p.parent() {
            Some(parent) => parent.to_path_buf(),
            None => return false,
        };
        for _ in 0..climb {
            if let Some(e) = self.entry(&cur, 0) {
                return e.kind == Some(DiskKind::Dir);
            }
            match cur.parent() {
                Some(above) if above != cur => cur = above.to_path_buf(),
                _ => return false,
            }
        }
        false
    }
}

// ---------- Path display formatting ----------

fn strip_prefix_rel(abs: &Path, base: &Path) -> Option<String> {
    let abs_norm = upath::normalize_lexical(&upath::strip_verbatim(abs));
    let base_norm = upath::normalize_lexical(&upath::strip_verbatim(base));
    let abs_key = upath::norm_key(&abs_norm);
    let base_key = upath::norm_key(&base_norm);
    if base_key.is_empty() {
        return None;
    }
    if abs_key == base_key {
        return Some(".".to_owned());
    }
    let matches = if base_key == "/" {
        abs_key.starts_with('/')
    } else {
        abs_key
            .strip_prefix(&base_key)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    if !matches {
        return None;
    }
    // Re-compute case-preserving relative path using original normalized components
    let abs_fwd = upath::forward(&abs_norm);
    let base_fwd = upath::forward(&base_norm);
    let base_trim = if base_fwd.len() > 1 {
        base_fwd.trim_end_matches('/')
    } else {
        base_fwd.as_str()
    };
    if let Some(rest) = strip_prefix_ci_aware(&abs_fwd, base_trim) {
        let clean = rest.trim_start_matches('/');
        return Some(if clean.is_empty() {
            ".".to_owned()
        } else {
            clean.to_owned()
        });
    }
    // Fallback if symlink canonicalization differed between abs and base
    if let (Ok(ra), Ok(rb)) = (fs::canonicalize(&abs_norm), fs::canonicalize(&base_norm)) {
        let ra_f = upath::forward(&upath::strip_verbatim(&ra));
        let rb_f = upath::forward(&upath::strip_verbatim(&rb));
        let rb_t = if rb_f.len() > 1 {
            rb_f.trim_end_matches('/')
        } else {
            rb_f.as_str()
        };
        if let Some(rest) = strip_prefix_ci_aware(&ra_f, rb_t) {
            let clean = rest.trim_start_matches('/');
            return Some(if clean.is_empty() {
                ".".to_owned()
            } else {
                clean.to_owned()
            });
        }
    }
    None
}

fn strip_prefix_ci_aware<'a>(hay: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix == "/" {
        return hay.strip_prefix('/');
    }
    if hay.len() < prefix.len() {
        return None;
    }
    let head = hay.get(..prefix.len())?;
    let equal = if cfg!(any(windows, target_os = "macos")) {
        head.eq_ignore_ascii_case(prefix)
    } else {
        head == prefix
    };
    if !equal {
        return None;
    }
    let tail = &hay[prefix.len()..];
    if tail.is_empty() || tail.starts_with('/') {
        Some(tail)
    } else {
        None
    }
}

/// Formats an absolute local path relative to `root` when inside it, or as `"~/..."` / forward-slash
/// path with `outside_workspace = true` when outside.
pub(crate) fn format_display_path(abs: &Path, root: Option<&Path>) -> (String, bool) {
    let norm = upath::normalize_lexical(&upath::strip_verbatim(abs));
    if let Some(r) = root {
        if let Some(rel) = strip_prefix_rel(&norm, r) {
            return (rel, false);
        }
    }
    if let Some(home) = upath::user_home() {
        if let Some(rel) = strip_prefix_rel(&norm, &home) {
            if rel != "." {
                return (format!("~/{rel}"), true);
            }
            return ("~".to_owned(), true);
        }
    }
    (upath::forward(&norm), true)
}

/// Converts a shell command JSON value (string or string-array `["bash", "-lc", "..."]`) to one
/// command string.
pub(crate) fn command_line_from_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Array(items) if !items.is_empty() && items.len() <= 64 => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                let s = item.as_str()?;
                if s.contains('\'') {
                    return None;
                }
                let plain = !s.is_empty()
                    && s.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || b"_./:=@%+-".contains(&b)
                    });
                if plain {
                    parts.push(s.to_owned());
                } else {
                    parts.push(format!("'{s}'"));
                }
            }
            Some(parts.join(" "))
        }
        _ => None,
    }
}

// ---------- Lexer ----------

fn after_heredocs(bytes: &[u8], from: usize, marks: &mut Vec<String>) -> usize {
    let mut at = from;
    for mark in marks.drain(..) {
        while at < bytes.len() {
            let end = bytes[at..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |p| at + p);
            let mut line = &bytes[at..end];
            if line.ends_with(b"\r") {
                line = &line[..line.len() - 1];
            }
            while line.starts_with(b"\t") {
                line = &line[1..];
            }
            at = (end + 1).min(bytes.len());
            if line == mark.as_bytes() {
                break;
            }
        }
    }
    at.min(bytes.len())
}

fn parse_heredoc_mark(slice: &str) -> Option<(String, usize)> {
    let mut i = 2; // past "<<"
    let b = slice.as_bytes();
    if b.get(i) == Some(&b'-') {
        i += 1;
    }
    while matches!(b.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    let q = b.get(i).copied();
    if matches!(q, Some(b'\'' | b'"')) {
        let quote = q.unwrap();
        let start = i + 1;
        let end = b[start..]
            .iter()
            .position(|&c| c == quote || c == b'\n')
            .map_or(b.len(), |p| start + p);
        if b.get(end) == Some(&quote) {
            let mark = slice[start..end].to_owned();
            return (!mark.is_empty()).then_some((mark, end + 1));
        }
        return None;
    }
    if b.get(i) == Some(&b'\\') {
        i += 1;
    }
    let start = i;
    while i < b.len() && !b" \t\r\n;&|<>()'\"".contains(&b[i]) {
        i += 1;
    }
    let mark = slice[start..i].to_owned();
    (!mark.is_empty()).then_some((mark, i))
}

fn floor_char_boundary(s: &str, max: usize) -> usize {
    let mut end = max.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn closing_paren(text: &str, at: usize) -> usize {
    let b = text.as_bytes();
    let mut marks = Vec::new();
    let mut depth = 0usize;
    let mut j = at;
    while j < b.len() {
        match b[j] {
            b'\'' => {
                j += 1;
                while j < b.len() && b[j] != b'\'' {
                    j += 1;
                }
            }
            b'"' => {
                j += 1;
                while j < b.len() && b[j] != b'"' {
                    if b[j] == b'\\' {
                        j += 1;
                    }
                    j += 1;
                }
            }
            b'<' if b.get(j + 1) == Some(&b'<') && b.get(j + 2) != Some(&b'<') => {
                let end = (j + 200).min(b.len());
                let slice = &text[j..floor_char_boundary(text, end)];
                if let Some((mark, consumed)) = parse_heredoc_mark(slice) {
                    marks.push(mark);
                    j += consumed.saturating_sub(1);
                }
            }
            b'\n' if !marks.is_empty() => {
                j = after_heredocs(b, j + 1, &mut marks).saturating_sub(1);
            }
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return j;
                }
            }
            _ => {}
        }
        j += 1;
    }
    b.len()
}

fn lex(text: &str, mode: ShellMode, nested: &mut Vec<String>) -> Vec<LexItem> {
    let posix = mode == ShellMode::Posix;
    let b = text.as_bytes();
    let n = b.len();
    let mut out: Vec<LexItem> = Vec::new();
    let mut heredocs: Vec<String> = Vec::new();
    let mut brackets: Vec<bool> = Vec::new();
    let mut word: Option<Word> = None;
    let mut braces = 0usize;
    let mut i = 0usize;
    let mut called = false;

    fn open<'a>(word: &'a mut Option<Word>, called: &mut bool) -> &'a mut Word {
        if word.is_none() {
            *word = Some(Word::new(*called));
            *called = false;
        }
        word.as_mut().unwrap()
    }
    let close = |word: &mut Option<Word>, out: &mut Vec<LexItem>, braces: &mut usize| {
        if let Some(w) = word.take() {
            out.push(LexItem::Word(w));
            *braces = 0;
        }
    };
    let push_sep = |word: &mut Option<Word>, out: &mut Vec<LexItem>, braces: &mut usize| {
        close(word, out, braces);
        if !matches!(out.last(), None | Some(LexItem::Sep { .. })) {
            out.push(LexItem::Sep {
                pipe: false,
                plain: false,
            });
        }
    };
    let push_pipe = |word: &mut Option<Word>, out: &mut Vec<LexItem>, braces: &mut usize| {
        close(word, out, braces);
        match out.last_mut() {
            None => {}
            Some(last @ LexItem::Sep { .. }) => {
                *last = LexItem::Sep {
                    pipe: true,
                    plain: false,
                };
            }
            Some(_) => {
                out.push(LexItem::Sep {
                    pipe: true,
                    plain: true,
                });
            }
        }
    };
    let drop_stream_prefix = |word: &mut Option<Word>, out: &mut Vec<LexItem>, braces: &mut usize| {
        if let Some(w) = word.as_ref() {
            if !w.q && (w.w == "*" || (!w.w.is_empty() && w.w.bytes().all(|c| c.is_ascii_digit())))
            {
                *word = None;
            }
        }
        close(word, out, braces);
    };

    while i < n && out.len() < MAX_ITEMS {
        let c = b[i];
        let d = b.get(i + 1).copied();
        if c == b'\n' || c == b'\r' {
            push_sep(&mut word, &mut out, &mut braces);
            i += 1;
            if c == b'\n' && !heredocs.is_empty() {
                i = after_heredocs(b, i, &mut heredocs);
            }
            continue;
        }
        if c == b' ' || c == b'\t' {
            close(&mut word, &mut out, &mut braces);
            i += 1;
            continue;
        }
        if c == b'\'' {
            let fresh = word.is_none();
            let w = open(&mut word, &mut called);
            w.q = true;
            if fresh {
                w.q0 = true;
            }
            i += 1;
            while i < n {
                if b[i] != b'\'' {
                    let ch = text[i..].chars().next().unwrap();
                    if ch == '$' {
                        w.lit = true;
                    }
                    if w.w.len() < MAX_WORD_BYTES {
                        w.w.push(ch);
                    }
                    i += ch.len_utf8();
                    continue;
                }
                if !posix && b.get(i + 1) == Some(&b'\'') {
                    if w.w.len() < MAX_WORD_BYTES {
                        w.w.push('\'');
                    }
                    i += 2;
                    continue;
                }
                i += 1;
                break;
            }
            continue;
        }
        if c == b'"' {
            let fresh = word.is_none();
            let w = open(&mut word, &mut called);
            w.q = true;
            if fresh {
                w.q0 = true;
            }
            i += 1;
            while i < n {
                let e = b[i];
                if e == b'"' {
                    if !posix && b.get(i + 1) == Some(&b'"') {
                        if w.w.len() < MAX_WORD_BYTES {
                            w.w.push('"');
                        }
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                if e == b'\\' && posix && i + 1 < n && b"$`\"\\\n".contains(&b[i + 1]) {
                    i += 1;
                    let esc = b[i];
                    if esc == b'$' || esc == b'`' {
                        w.dyn_val = true;
                    } else if esc != b'\n' && w.w.len() < MAX_WORD_BYTES {
                        w.w.push(esc as char);
                    }
                    i += 1;
                    continue;
                }
                if e == b'`' {
                    w.dyn_val = true;
                    i += 1;
                    if !posix && i < n {
                        i += text[i..].chars().next().map_or(0, char::len_utf8);
                    }
                    continue;
                }
                if e == b'$' && b.get(i + 1) == Some(&b'(') {
                    let end = closing_paren(text, i + 1);
                    if i + 2 <= end {
                        nested.push(text[i + 2..end].to_owned());
                    }
                    w.dyn_val = true;
                    i = (end + 1).min(n);
                    continue;
                }
                let ch = text[i..].chars().next().unwrap();
                if w.w.len() < MAX_WORD_BYTES {
                    w.w.push(ch);
                }
                i += ch.len_utf8();
            }
            continue;
        }
        if c == b'\\' && posix {
            if d == Some(b'\n') {
                i += 2;
                continue;
            }
            if d == Some(b'\r') && b.get(i + 2) == Some(&b'\n') {
                i += 3;
                continue;
            }
            if i + 1 < n {
                let fresh = word.is_none();
                let w = open(&mut word, &mut called);
                w.q = true;
                if fresh {
                    w.q0 = true;
                }
                let ch = text[i + 1..].chars().next().unwrap();
                if ch == '$' {
                    w.lit = true;
                }
                if w.w.len() < MAX_WORD_BYTES {
                    w.w.push(ch);
                }
                i += 1 + ch.len_utf8();
            } else {
                i += 1;
            }
            continue;
        }
        if c == b'`' {
            if d == Some(b'\n') {
                i += 2;
                continue;
            }
            if d == Some(b'\r') && b.get(i + 2) == Some(&b'\n') {
                i += 3;
                continue;
            }
            open(&mut word, &mut called).dyn_val = true;
            if !posix {
                i += 1;
                if i < n {
                    i += text[i..].chars().next().map_or(0, char::len_utf8);
                }
                continue;
            }
            if let Some(rel) = b[i + 1..].iter().position(|&ch| ch == b'`') {
                let end = i + 1 + rel;
                nested.push(text[i + 1..end].to_owned());
                i = end + 1;
            } else {
                i = n;
            }
            continue;
        }
        if c == b'$' && d == Some(b'(') {
            let end = closing_paren(text, i + 1);
            if i + 2 <= end {
                nested.push(text[i + 2..end].to_owned());
            }
            open(&mut word, &mut called).dyn_val = true;
            i = (end + 1).min(n);
            continue;
        }
        if c == b'#' && word.is_none() {
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'@' && !posix && word.is_none() && matches!(d, Some(b'\'' | b'"')) {
            // PowerShell here-string
            let quote = d.unwrap();
            let mut k = i + 2;
            while k < n && matches!(b[k], b' ' | b'\t') {
                k += 1;
            }
            if b.get(k) == Some(&b'\r') {
                k += 1;
            }
            if b.get(k) == Some(&b'\n') {
                open(&mut word, &mut called).dyn_val = true;
                let needle = [b'\n', quote, b'@'];
                if let Some(pos) = b[k..].windows(3).position(|w| w == needle) {
                    i = k + pos + 3;
                } else {
                    i = n;
                }
                continue;
            }
        }
        if c == b'|' {
            if d == Some(b'|') {
                push_sep(&mut word, &mut out, &mut braces);
                i += 2;
            } else {
                push_pipe(&mut word, &mut out, &mut braces);
                i += if d == Some(b'&') { 2 } else { 1 };
            }
            continue;
        }
        if c == b';' {
            push_sep(&mut word, &mut out, &mut braces);
            i += 1;
            continue;
        }
        if c == b'&' {
            if d == Some(b'>') {
                drop_stream_prefix(&mut word, &mut out, &mut braces);
                out.push(LexItem::Redir(RedirKind::Write));
                i += if b.get(i + 2) == Some(&b'>') { 3 } else { 2 };
                continue;
            }
            push_sep(&mut word, &mut out, &mut braces);
            called = !posix && d != Some(b'&');
            i += if d == Some(b'&') { 2 } else { 1 };
            continue;
        }
        if c == b'@' && d == Some(b'(') && !posix && word.is_none() {
            brackets.push(true);
            i += 2;
            continue;
        }
        if c == b'(' {
            brackets.push(false);
            push_sep(&mut word, &mut out, &mut braces);
            i += 1;
            continue;
        }
        if c == b')' {
            if brackets.pop() == Some(true) {
                close(&mut word, &mut out, &mut braces);
            } else {
                push_sep(&mut word, &mut out, &mut braces);
            }
            i += 1;
            continue;
        }
        if c == b'{' {
            if word.is_none() && d == Some(b'}') {
                open(&mut word, &mut called).dyn_val = true;
                i += 2;
                continue;
            }
            if let Some(w) = word.as_mut() {
                if w.w.len() < MAX_WORD_BYTES {
                    w.w.push('{');
                }
                braces += 1;
            } else {
                push_sep(&mut word, &mut out, &mut braces);
            }
            i += 1;
            continue;
        }
        if c == b'}' {
            if let Some(w) = word.as_mut() {
                if braces > 0 {
                    if w.w.len() < MAX_WORD_BYTES {
                        w.w.push('}');
                    }
                    braces -= 1;
                    i += 1;
                    continue;
                }
            }
            push_sep(&mut word, &mut out, &mut braces);
            i += 1;
            continue;
        }
        if c == b'<' {
            if d == Some(b'#') {
                close(&mut word, &mut out, &mut braces);
                if let Some(pos) = b[i + 2..].windows(2).position(|w| w == b"#>") {
                    i = i + 2 + pos + 2;
                } else {
                    i = n;
                }
                continue;
            }
            if d == Some(b'<') {
                if b.get(i + 2) == Some(&b'<') {
                    drop_stream_prefix(&mut word, &mut out, &mut braces);
                    out.push(LexItem::Redir(RedirKind::Text));
                    i += 3;
                    continue;
                }
                drop_stream_prefix(&mut word, &mut out, &mut braces);
                let end = (i + 200).min(n);
                let slice = &text[i..floor_char_boundary(text, end)];
                if let Some((mark, consumed)) = parse_heredoc_mark(slice) {
                    heredocs.push(mark);
                    i += consumed;
                } else {
                    i += 2;
                }
                continue;
            }
            if d == Some(b'(') {
                close(&mut word, &mut out, &mut braces);
                i += 1;
                continue;
            }
            if d == Some(b'&') {
                i += 2;
                while i < n && (b[i].is_ascii_digit() || b[i] == b'-') {
                    i += 1;
                }
                continue;
            }
            drop_stream_prefix(&mut word, &mut out, &mut braces);
            out.push(LexItem::Redir(RedirKind::Read));
            i += 1;
            continue;
        }
        if c == b'>' {
            i += if matches!(d, Some(b'>' | b'|')) {
                2
            } else {
                1
            };
            if b.get(i) == Some(&b'&')
                && b.get(i + 1)
                    .is_some_and(|ch| ch.is_ascii_digit() || *ch == b'-')
            {
                i += 1;
                while i < n && (b[i].is_ascii_digit() || b[i] == b'-') {
                    i += 1;
                }
                if let Some(w) = word.as_ref() {
                    if !w.q && !w.w.is_empty() && w.w.bytes().all(|ch| ch.is_ascii_digit()) {
                        word = None;
                    }
                }
                continue;
            }
            if b.get(i) == Some(&b'&') {
                i += 1;
            }
            if b.get(i) == Some(&b'(') {
                close(&mut word, &mut out, &mut braces);
                continue;
            }
            drop_stream_prefix(&mut word, &mut out, &mut braces);
            out.push(LexItem::Redir(RedirKind::Write));
            continue;
        }
        if c == b',' && !posix {
            close(&mut word, &mut out, &mut braces);
            i += 1;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        let w = open(&mut word, &mut called);
        if w.w.len() < MAX_WORD_BYTES {
            w.w.push(ch);
        }
        i += ch.len_utf8();
    }
    close(&mut word, &mut out, &mut braces);
    out
}

// ---------- Shell interpreter state ----------

struct ShellTouch {
    path: PathBuf,
    kind: DiskKind,
    op: &'static str,
}

struct ShellState {
    cwd: Option<PathBuf>,
    root: Option<PathBuf>,
    home: Option<PathBuf>,
    disk: DiskProbe,
    found: Vec<(String, ShellTouch)>,
    vars: HashMap<String, Option<Vec<String>>>,
    env: HashMap<String, String>,
    mode: ShellMode,
}

impl ShellState {
    fn new(cwd: PathBuf, root: Option<PathBuf>, mode: ShellMode) -> Self {
        let mut env = HashMap::new();
        for name in ["TEMP", "TMP", "TMPDIR", "APPDATA", "LOCALAPPDATA"] {
            let val = if matches!(name, "APPDATA" | "LOCALAPPDATA") {
                std::env::var(name).ok()
            } else {
                Some(std::env::temp_dir().to_string_lossy().into_owned())
            };
            if let Some(v) = val {
                let p = PathBuf::from(&v);
                if v.len() <= MAX_WORD_BYTES && is_local_abs_path(&p) {
                    env.insert(
                        name.to_owned(),
                        upath::normalize_lexical(&p).to_string_lossy().into_owned(),
                    );
                }
            }
        }
        Self {
            cwd: Some(cwd),
            root,
            home: upath::user_home(),
            disk: DiskProbe::new(),
            found: Vec::new(),
            vars: HashMap::new(),
            env,
            mode,
        }
    }

    fn set_var(&mut self, name: &str, values: Option<Vec<String>>) {
        let key = if self.mode == ShellMode::Posix {
            name.to_owned()
        } else {
            name.to_ascii_lowercase()
        };
        self.vars.remove(&key);
        if self.vars.len() >= MAX_VARS {
            if let Some(first) = self.vars.keys().next().cloned() {
                self.vars.remove(&first);
            }
        }
        let kept = values.and_then(|mut vs| {
            vs.retain(|s| !s.is_empty());
            vs.truncate(MAX_VAR_VALUES);
            (!vs.is_empty()).then_some(vs)
        });
        self.vars.insert(key, kept);
    }

    fn value_of(&self, reference: &str) -> Option<Vec<String>> {
        let (scope, name) = match reference.split_once(':') {
            Some((s, n)) => (s.to_ascii_lowercase(), n),
            None => (String::new(), reference),
        };
        let posix = self.mode == ShellMode::Posix;
        let is_env = scope == "env";
        let key = if posix {
            name.to_owned()
        } else if is_env {
            format!("env:{}", name.to_ascii_lowercase())
        } else {
            name.to_ascii_lowercase()
        };
        if let Some(val) = self.vars.get(&key) {
            return val.clone();
        }
        let upper = name.to_ascii_uppercase();
        if !posix && !is_env && upper != "HOME" && upper != "PWD" {
            return None;
        }
        if posix && !cfg!(windows) && name != upper {
            return None;
        }
        if upper == "PWD" {
            return self
                .cwd
                .as_ref()
                .map(|p| vec![p.to_string_lossy().into_owned()]);
        }
        if upper == "HOME" || upper == "USERPROFILE" {
            return self
                .home
                .as_ref()
                .map(|p| vec![p.to_string_lossy().into_owned()]);
        }
        self.env.get(&upper).map(|v| vec![v.clone()])
    }

    fn add(&mut self, abs: PathBuf, kind: DiskKind, op: &'static str) -> Option<PathBuf> {
        let key = upath::norm_key(&abs);
        if let Some((_, existing)) = self.found.iter_mut().find(|(k, _)| *k == key) {
            if op_rank(op) > op_rank(existing.op) {
                existing.op = op;
            }
            return Some(existing.path.clone());
        }
        if self.found.len() >= MAX_TOUCHES {
            return None;
        }
        self.found.push((
            key,
            ShellTouch {
                path: abs.clone(),
                kind,
                op,
            },
        ));
        Some(abs)
    }
}

fn leading_home_prefix(s: &str) -> Option<&str> {
    let prefixes = [
        "~",
        "$HOME",
        "${HOME}",
        "$env:USERPROFILE",
        "$env:HOME",
        "${env:USERPROFILE}",
        "%USERPROFILE%",
        "%HOME%",
    ];
    for pref in prefixes {
        if s.as_bytes()
            .get(..pref.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(pref.as_bytes()))
        {
            let next = s.as_bytes().get(pref.len()).copied();
            if matches!(next, None | Some(b'/' | b'\\')) {
                return Some(&s[..pref.len()]);
            }
        }
    }
    None
}

fn expand_home(raw: &str, home: Option<&Path>) -> Option<String> {
    if let Some(pref) = leading_home_prefix(raw) {
        let rest = raw[pref.len()..].trim_start_matches(['/', '\\']);
        if rest.is_empty() {
            return None;
        }
        let h = home?;
        return Some(h.join(rest).to_string_lossy().into_owned());
    }
    if raw.starts_with('~') {
        return None;
    }
    Some(raw.to_owned())
}

fn to_abs_local(raw: &str, base: Option<&Path>, allow_dots: bool) -> Option<PathBuf> {
    if raw.is_empty() || upath::is_unc_path(Path::new(raw)) {
        return None;
    }
    let mut s = raw.to_owned();
    if cfg!(windows) {
        // Git Bash / WSL drive syntax `/c/...` or `/mnt/c/...`
        let stripped = s.strip_prefix("/mnt/").or_else(|| s.strip_prefix('/'));
        if let Some(rest) = stripped {
            let rb = rest.as_bytes();
            if rb.len() >= 3 && rb[0].is_ascii_alphabetic() && rb[1] == b'/' {
                let drive = (rb[0] as char).to_ascii_uppercase();
                s = format!("{drive}:\\{}", &rest[2..]);
            } else {
                return None;
            }
        } else if s.starts_with('\\') {
            return None;
        }
        let sb = s.as_bytes();
        let has_drive = sb.len() >= 2 && sb[0].is_ascii_alphabetic() && sb[1] == b':';
        if has_drive {
            if !matches!(sb.get(2), Some(b'\\' | b'/')) || s[2..].contains(':') {
                return None;
            }
        } else if s.contains(':') {
            return None;
        }
    } else if s.contains(':') || s.contains('\\') {
        return None;
    }
    if is_host_device_or_pseudo(&s) {
        return None;
    }
    if s == "-" {
        return None;
    }
    if !allow_dots {
        let trimmed = s.trim_end_matches(['/', '\\']);
        if trimmed == "." || trimmed == ".." {
            return None;
        }
    }
    let p = PathBuf::from(&s);
    let abs = if p.is_absolute() {
        p
    } else {
        base?.join(p)
    };
    let lex = upath::normalize_lexical(&abs);
    is_local_abs_path(&lex).then_some(lex)
}

fn is_numeric_word(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    if s.is_empty() {
        return false;
    }
    let mut dot = false;
    for b in s.bytes() {
        if b == b'.' && !dot {
            dot = true;
        } else if !b.is_ascii_digit() {
            return false;
        }
    }
    true
}

fn contains_pct_env(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let Some(rel) = b[i + 1..].iter().position(|&c| c == b'%') {
                let inner = &b[i + 1..i + 1 + rel];
                if !inner.is_empty()
                    && (inner[0].is_ascii_alphabetic() || inner[0] == b'_')
                    && inner.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_')
                {
                    return true;
                }
                i += rel + 1;
            }
        }
        i += 1;
    }
    false
}

struct Located {
    abs: PathBuf,
    glob: bool,
}

fn locate(word: &Word, st: &mut ShellState, base: Option<&Path>, allow_dots: bool) -> Option<Located> {
    if word.dyn_val {
        return None;
    }
    let raw = word.w.as_str();
    if raw.is_empty()
        || raw.len() > MAX_WORD_BYTES
        || raw.bytes().any(|b| b < 0x20 || b == 0x7f)
        || is_numeric_word(raw)
    {
        return None;
    }
    let p = expand_home(raw, st.home.as_deref())?;
    if p.contains(['$', '`', '<', '>', '|', '"', '\''])
        || contains_pct_env(&p)
        || p.contains("://")
    {
        return None;
    }
    let from = base.or(st.cwd.as_deref());
    let star = p.find(['*', '?', '[', ']', '{', '}']);
    let Some(star_idx) = star else {
        let abs = to_abs_local(&p, from, allow_dots)?;
        return Some(Located { abs, glob: false });
    };
    if word.q {
        if let Some(whole) = to_abs_local(&p, from, allow_dots) {
            if st.disk.kind_at(&whole).is_some() {
                return Some(Located {
                    abs: whole,
                    glob: false,
                });
            }
        }
    }
    let lead = &p[..star_idx];
    let cut = lead.rfind(['/', '\\'])?;
    if cut < 1 {
        return None;
    }
    let abs = to_abs_local(&lead[..cut], from, allow_dots)?;
    Some(Located { abs, glob: true })
}

fn touch_existing(
    word: &Word,
    st: &mut ShellState,
    op: &'static str,
    dir_op: Option<&'static str>,
) -> Option<(PathBuf, DiskKind)> {
    let target = locate(word, st, None, false)?;
    let kind = st.disk.kind_at(&target.abs)?;
    if target.glob && kind != DiskKind::Dir {
        return None;
    }
    let eff_op = if kind == DiskKind::File || op != "read" {
        op
    } else if target.glob {
        "search"
    } else {
        dir_op.unwrap_or(op)
    };
    let abs = st.add(target.abs, kind, eff_op)?;
    Some((abs, kind))
}

fn touch_certain(
    word: &Word,
    st: &mut ShellState,
    guess: DiskKind,
    op: &'static str,
) -> Option<(PathBuf, DiskKind)> {
    let target = locate(word, st, None, false)?;
    let mut kind = st.disk.kind_at(&target.abs);
    if target.glob && kind != Some(DiskKind::Dir) {
        return None;
    }
    let resolved_kind = match kind.take() {
        Some(k) => k,
        None => {
            let climb = if guess == DiskKind::Dir { 3 } else { 1 };
            if !st.disk.has_folder(&target.abs, climb) {
                return None;
            }
            guess
        }
    };
    let abs = st.add(target.abs, resolved_kind, op)?;
    Some((abs, resolved_kind))
}

fn touch_destination(
    word: &Word,
    sources: &[(PathBuf, DiskKind)],
    st: &mut ShellState,
    rename: bool,
) {
    let beside = if rename
        && sources.len() == 1
        && !word.w.contains(['/', '\\'])
    {
        sources[0].0.parent().map(Path::to_path_buf)
    } else {
        None
    };
    let Some(target) = locate(word, st, beside.as_deref(), false) else {
        return;
    };
    if target.glob {
        return;
    }
    let kind = st.disk.kind_at(&target.abs);
    if kind == Some(DiskKind::Dir) && !sources.is_empty() {
        for (src_path, src_kind) in sources {
            if *src_kind == DiskKind::File {
                if let Some(name) = src_path.file_name() {
                    st.add(target.abs.join(name), DiskKind::File, "write");
                }
            } else {
                st.add(target.abs.clone(), DiskKind::Dir, "write");
            }
        }
        return;
    }
    if kind.is_none() && !st.disk.has_folder(&target.abs, 1) {
        return;
    }
    let final_kind = kind.unwrap_or_else(|| {
        if sources.iter().any(|(_, k)| *k == DiskKind::Dir) {
            DiskKind::Dir
        } else {
            DiskKind::File
        }
    });
    st.add(target.abs, final_kind, "write");
}

fn is_flag(word: &Word) -> bool {
    if word.q0 || word.w.len() <= 1 {
        return false;
    }
    if word.w.starts_with('-') {
        return true;
    }
    if cfg!(windows) && word.w.starts_with('/') && word.w.len() <= 3 {
        return word.w[1..]
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || b == b'?');
    }
    false
}

fn cmd_name_of(word: &Word) -> String {
    let last = word
        .w
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&word.w)
        .to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stripped) = last.strip_suffix(ext) {
            return stripped.to_owned();
        }
    }
    last
}

fn is_path_like(s: &str) -> bool {
    if s.contains('=') {
        return false;
    }
    if s.contains(['/', '\\']) {
        return true;
    }
    if s.starts_with('.') && s.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic) {
        return true;
    }
    if let Some((_, ext)) = s.rsplit_once('.') {
        return !ext.is_empty()
            && ext.len() <= 10
            && ext
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    }
    false
}

fn is_valid_ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_')
}

fn is_posix_assign(word: &Word) -> bool {
    if word.q0 {
        return false;
    }
    word.w
        .split_once('=')
        .is_some_and(|(lhs, _)| is_valid_ident(lhs))
}

fn parse_ps_var_name(s: &str) -> Option<&str> {
    let rest = s.strip_prefix('$')?;
    let inner = rest
        .strip_prefix('{')
        .and_then(|r| r.strip_suffix('}'))
        .unwrap_or(rest);
    if let Some((scope, name)) = inner.split_once(':') {
        if !scope.is_empty()
            && scope.bytes().all(|b| b.is_ascii_alphabetic())
            && is_valid_ident(name)
        {
            return Some(inner);
        }
        return None;
    }
    is_valid_ident(inner).then_some(inner)
}

fn expand_word(word: &Word, st: &ShellState) -> Vec<Word> {
    if word.dyn_val || word.lit || !word.w.contains('$') || word.w.len() > MAX_WORD_BYTES {
        return vec![word.clone()];
    }
    let head = leading_home_prefix(&word.w).unwrap_or("");
    let rest = &word.w[head.len()..];
    if !rest.contains('$') {
        return vec![word.clone()];
    }
    let posix = st.mode == ShellMode::Posix;
    let mut texts = vec![head.to_owned()];
    let b = rest.as_bytes();
    let mut at = 0usize;
    let mut i = 0usize;
    while i < b.len() {
        if b[i] != b'$' {
            i += 1;
            continue;
        }
        let plain = &rest[at..i];
        if plain.contains('$') {
            return vec![word.clone()];
        }
        let (var_ref, end) = if b.get(i + 1) == Some(&b'{') {
            let Some(rel_close) = b[i + 2..].iter().position(|&c| c == b'}') else {
                return vec![word.clone()];
            };
            let inner = &rest[i + 2..i + 2 + rel_close];
            let valid = if posix {
                is_valid_ident(inner)
            } else {
                parse_ps_var_name(&format!("${inner}")).is_some()
            };
            if !valid {
                return vec![word.clone()];
            }
            (inner, i + 2 + rel_close + 1)
        } else {
            let start = i + 1;
            let mut k = start;
            if !posix {
                let mut sc = start;
                while sc < b.len() && b[sc].is_ascii_alphabetic() {
                    sc += 1;
                }
                if sc > start && b.get(sc) == Some(&b':') {
                    k = sc + 1;
                }
            }
            if k >= b.len() || !(b[k].is_ascii_alphabetic() || b[k] == b'_') {
                return vec![word.clone()];
            }
            k += 1;
            while k < b.len() && (b[k].is_ascii_alphanumeric() || b[k] == b'_') {
                k += 1;
            }
            (&rest[start..k], k)
        };
        if !posix && !word.q {
            let after = &rest[end..];
            if after.starts_with('[')
                || (after.starts_with('.')
                    && after
                        .as_bytes()
                        .get(1)
                        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_'))
            {
                return vec![word.clone()];
            }
        }
        let Some(vals) = st.value_of(var_ref) else {
            return vec![word.clone()];
        };
        let mut next_texts = Vec::new();
        for t in &texts {
            for v in &vals {
                if next_texts.len() >= MAX_VAR_VALUES {
                    break;
                }
                next_texts.push(format!("{t}{plain}{v}"));
            }
        }
        texts = next_texts;
        at = end;
        i = end;
    }
    let tail = &rest[at..];
    if tail.contains('$') {
        return vec![word.clone()];
    }
    texts
        .into_iter()
        .map(|t| Word {
            w: format!("{t}{tail}"),
            q: word.q,
            q0: word.q0,
            dyn_val: false,
            lit: false,
            call: word.call,
        })
        .collect()
}

fn values_of(words: &[Word], st: &ShellState) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for w in words {
        if w.dyn_val || w.w.is_empty() {
            return None;
        }
        let made = expand_word(w, st);
        for m in &made {
            let lead_len = leading_home_prefix(&m.w).map_or(0, str::len);
            if !m.lit && m.w[lead_len..].contains('$') {
                return None;
            }
        }
        for m in made {
            if out.len() < MAX_VAR_VALUES {
                out.push(m.w);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

fn is_ps_value_list(words: &[Word]) -> bool {
    !words.is_empty()
        && !words[0].call
        && words
            .iter()
            .all(|w| w.q0 || parse_ps_var_name(&w.w).is_some())
}

fn try_declare(words: &[Word], st: &mut ShellState, piped: bool) -> bool {
    let Some(first) = words.first() else {
        return false;
    };
    if st.mode == ShellMode::Posix {
        if first.w == "for" && !first.q {
            if let Some(var_w) = words.get(1).filter(|w| is_valid_ident(&w.w)) {
                let listed = if words.get(2).is_some_and(|w| w.w == "in" && !w.q) {
                    &words[3..]
                } else {
                    &[]
                };
                let mut has_glob = false;
                for w in listed {
                    if !w.q && w.w.contains(['*', '?', '[', ']']) {
                        has_glob = true;
                        touch_existing(w, st, "read", None);
                    }
                }
                let vals = if has_glob {
                    None
                } else {
                    values_of(listed, st)
                };
                st.set_var(&var_w.w, vals);
                return true;
            }
        }
        let mut at = 0usize;
        if !first.q
            && matches!(
                first.w.as_str(),
                "export" | "local" | "declare" | "typeset" | "readonly"
            )
        {
            at = 1;
            while at < words.len() && is_flag(&words[at]) {
                at += 1;
            }
        }
        let rest = &words[at..];
        if rest.is_empty()
            || !rest
                .iter()
                .all(|w| is_posix_assign(w) || (at > 0 && is_valid_ident(&w.w)))
        {
            return false;
        }
        for w in rest {
            if let Some((lhs, rhs)) = w.w.split_once('=') {
                let mut rhs_w = w.clone();
                rhs_w.w = rhs.to_owned();
                let vals = values_of(&[rhs_w], st);
                st.set_var(lhs, vals);
            }
        }
        return true;
    }

    // PowerShell variable assignment / foreach
    let Some(raw_name) = (!first.q).then(|| parse_ps_var_name(&first.w)).flatten() else {
        return false;
    };
    let Some(op_w) = words.get(1).filter(|w| !w.q) else {
        return false;
    };
    let key = if let Some(rest) = raw_name.strip_prefix("env:").or_else(|| {
        raw_name
            .get(..4)
            .filter(|s| s.eq_ignore_ascii_case("env:"))
            .map(|_| &raw_name[4..])
    }) {
        format!("env:{rest}")
    } else if let Some((_, after)) = raw_name.split_once(':') {
        after.to_owned()
    } else {
        raw_name.to_owned()
    };
    let rest = &words[2..];
    if op_w.w.eq_ignore_ascii_case("in") {
        let vals = if is_ps_value_list(rest) {
            values_of(rest, st)
        } else {
            None
        };
        st.set_var(&key, vals);
        return true;
    }
    if !matches!(op_w.w.as_str(), "=" | "+=" | "-=" | "*=" | "/=") {
        return false;
    }
    if op_w.w != "=" || piped {
        st.set_var(&key, None);
        return piped && is_ps_value_list(rest);
    }
    if is_ps_value_list(rest) {
        let vals = values_of(rest, st);
        st.set_var(&key, vals);
        return true;
    }
    if rest
        .first()
        .is_some_and(|w| !w.q && w.w.eq_ignore_ascii_case("join-path"))
    {
        let mut parts = Vec::new();
        let mut ok = true;
        for w in &rest[1..] {
            if !w.q0 && is_flag(w) {
                continue;
            }
            match values_of(std::slice::from_ref(w), st) {
                Some(v) if v.len() == 1 => parts.push(v[0].clone()),
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok && parts.len() > 1 {
            let mut joined = parts[0].clone();
            let sep = if cfg!(windows) { '\\' } else { '/' };
            for part in &parts[1..] {
                let left = joined.trim_end_matches(['/', '\\']);
                let right = part.trim_start_matches(['/', '\\']);
                joined = format!("{left}{sep}{right}");
            }
            st.set_var(&key, Some(vec![joined]));
            return true;
        }
        st.set_var(&key, None);
        return false;
    }
    st.set_var(&key, None);
    false
}

struct ParsedArgs {
    pos: Vec<Word>,
    named: Vec<Word>,
    dests: Vec<Word>,
    renames: Vec<Word>,
    inline: Vec<Word>,
    flags: HashMap<String, String>,
}

fn read_args(
    words: &[Word],
    from: usize,
    sp: Option<&CmdSpec>,
    extra_value_flags: Option<&[&str]>,
) -> ParsedArgs {
    let mut a = ParsedArgs {
        pos: Vec::new(),
        named: Vec::new(),
        dests: Vec::new(),
        renames: Vec::new(),
        inline: Vec::new(),
        flags: HashMap::new(),
    };
    let mut options = true;
    let mut i = from;
    while i < words.len() {
        let word = &words[i];
        if !options || !is_flag(word) {
            a.pos.push(word.clone());
            i += 1;
            continue;
        }
        if word.w == "--" {
            options = false;
            i += 1;
            continue;
        }
        let low = word.w.to_ascii_lowercase();
        let cut = if low.starts_with("--") {
            low.find('=')
        } else if low.starts_with('-') {
            low.find(':').filter(|&idx| {
                idx > 1
                    && idx + 1 < low.len()
                    && low[1..idx].bytes().all(|b| b.is_ascii_alphabetic())
            })
        } else {
            None
        };
        let (flag, inline) = match cut {
            Some(idx) => {
                let mut w = word.clone();
                w.w = word.w[idx + 1..].to_owned();
                (low[..idx].to_owned(), Some(w))
            }
            None => (low, None),
        };
        let take_val = |i: &mut usize, inline: Option<Word>| -> Option<Word> {
            if inline.is_some() {
                inline
            } else if *i + 1 < words.len() {
                *i += 1;
                Some(words[*i].clone())
            } else {
                None
            }
        };
        if is_path_param(&flag) {
            if let Some(v) = take_val(&mut i, inline) {
                a.named.push(v);
            }
        } else if is_dest_param(&flag) || (sp.is_none() && is_out_flag(&flag)) {
            if let Some(v) = take_val(&mut i, inline) {
                a.dests.push(v);
            }
        } else if flag == "-newname" {
            if let Some(v) = take_val(&mut i, inline) {
                a.renames.push(v);
            }
        } else if is_value_param(&flag)
            || sp.is_some_and(|s| s.value_flags.contains(&flag.as_str()))
            || extra_value_flags.is_some_and(|f| f.contains(&flag.as_str()))
        {
            let v = take_val(&mut i, inline);
            a.flags
                .insert(flag, v.map_or_else(String::new, |w| w.w));
        } else {
            a.flags.insert(flag, "1".to_owned());
            if let Some(inl) = inline {
                a.inline.push(inl);
            }
        }
        i += 1;
    }
    a
}

fn eval_known(sp: &CmdSpec, rest: &[Word], st: &mut ShellState) {
    let a = read_args(rest, 1, Some(sp), None);
    let mut pos = a.pos;
    if sp.pattern
        && !["-e", "--regexp", "-f", "--file", "-pattern"]
            .iter()
            .any(|f| a.flags.contains_key(*f))
        && !pos.is_empty()
    {
        pos.remove(0);
    }
    let in_place = sp.in_place
        && a.flags.keys().any(|f| {
            f == "--in-place"
                || (f.starts_with('-')
                    && !f.starts_with("--")
                    && f[1..].bytes().all(|b| b.is_ascii_alphabetic())
                    && f.contains('i'))
        });
    let op = if in_place { "write" } else { sp.op };
    let mut sources: Vec<Word> = a.named.into_iter().chain(pos).collect();
    if let Some(max) = sp.max {
        sources.truncate(max);
    }
    let (mut dests, rename) = if !a.dests.is_empty() {
        (a.dests, sp.rename)
    } else if !a.renames.is_empty() {
        (a.renames, true)
    } else {
        (Vec::new(), sp.rename)
    };
    if sp.dest && dests.is_empty() && sources.len() > 1 {
        if let Some(last) = sources.pop() {
            dests.push(last);
        }
    }
    let recursive = a.flags.keys().any(|f| {
        matches!(f.as_str(), "-r" | "-recurse" | "--recursive")
            || (f.starts_with('-')
                && !f.starts_with("--")
                && f.len() >= 3
                && f.len() <= 4
                && f[1..].bytes().all(|b| b.is_ascii_alphabetic())
                && f.contains('r'))
    });
    let item_dir = sp.item_type
        && a.flags
            .get("-itemtype")
            .or_else(|| a.flags.get("-type"))
            .is_some_and(|v| {
                v.get(..3)
                    .is_some_and(|p| p.eq_ignore_ascii_case("dir"))
            });
    let guess = sp
        .kind_guess
        .or_else(|| item_dir.then_some(DiskKind::Dir))
        .unwrap_or(if sp.gone && recursive {
            DiskKind::Dir
        } else {
            DiskKind::File
        });
    let mut done = Vec::new();
    for word in sources.iter().take(MAX_ARGS) {
        let hit = if sp.certain {
            touch_certain(word, st, guess, op)
        } else {
            touch_existing(word, st, op, sp.dir_op)
        };
        if let Some(h) = hit {
            done.push(h);
        }
    }
    for word in dests.iter().take(2) {
        touch_destination(word, &done, st, rename);
    }
}

fn eval_other(rest: &[Word], name: &str, st: &mut ShellState) {
    let runs = is_interpreter(name) || shell_mode_of(name).is_some();
    let code_flags: Option<&[&str]> = if runs {
        Some(&[
            "-e",
            "-c",
            "-p",
            "-m",
            "-r",
            "--eval",
            "--print",
            "--require",
        ])
    } else {
        None
    };
    let a = read_args(rest, 1, None, code_flags);
    for word in a.named.iter().take(MAX_LOOSE) {
        touch_existing(word, st, "unknown", None);
    }
    let mut looked = 0usize;
    for word in a.pos.iter().chain(a.inline.iter()) {
        if looked >= MAX_LOOSE {
            break;
        }
        if !is_path_like(&word.w) {
            continue;
        }
        looked += 1;
        touch_existing(word, st, if runs { "read" } else { "unknown" }, None);
    }
    for word in a.dests.iter().take(2) {
        if is_path_like(&word.w) {
            touch_certain(word, st, DiskKind::File, "write");
        }
    }
}

fn eval_git(rest: &[Word], st: &mut ShellState) {
    let mut i = 1usize;
    let mut cwd = st.cwd.clone();
    while i < rest.len() {
        if rest[i].w == "-C" {
            if let Some(next_w) = rest.get(i + 1) {
                let target = locate(next_w, st, cwd.as_deref(), true);
                cwd = target.and_then(|t| {
                    (!t.glob && st.disk.kind_at(&t.abs) == Some(DiskKind::Dir)).then_some(t.abs)
                });
                i += 2;
                continue;
            }
        } else if rest[i].w == "-c" {
            i += 2;
            continue;
        } else if !is_flag(&rest[i]) {
            break;
        }
        i += 1;
    }
    let sub = rest
        .get(i)
        .map(|w| w.w.to_ascii_lowercase())
        .unwrap_or_default();
    let op = if is_git_write(&sub) {
        "write"
    } else if is_git_read(&sub) {
        "read"
    } else {
        "unknown"
    };
    let a = read_args(rest, i + 1, None, Some(GIT_VALUE_FLAGS));
    let saved_cwd = st.cwd.clone();
    st.cwd = cwd;
    let mut looked = 0usize;
    for word in &a.pos {
        if looked >= MAX_LOOSE {
            break;
        }
        if !is_path_like(&word.w) {
            continue;
        }
        looked += 1;
        if sub == "rm" || sub == "mv" {
            touch_certain(word, st, DiskKind::File, "write");
        } else {
            touch_existing(word, st, op, None);
        }
    }
    st.cwd = saved_cwd;
}

fn eval_cd(rest: &[Word], st: &mut ShellState) {
    let a = read_args(rest, 1, None, None);
    let target_w = a.named.first().or_else(|| a.pos.first());
    st.cwd = target_w.and_then(|w| {
        let loc = locate(w, st, None, true)?;
        (!loc.glob && st.disk.kind_at(&loc.abs) == Some(DiskKind::Dir)).then_some(loc.abs)
    });
}

fn eval_inner_shell(rest: &[Word], name: &str, st: &mut ShellState, depth: usize) -> bool {
    let Some(mode) = shell_mode_of(name) else {
        return false;
    };
    for i in 1..rest.len() {
        if rest[i].q0 {
            continue;
        }
        let f = rest[i].w.to_ascii_lowercase();
        let runs = if name == "cmd" {
            f == "/c" || f == "/k"
        } else if mode == ShellMode::Posix {
            f.starts_with('-')
                && !f.starts_with("--")
                && f.len() >= 2
                && f.len() <= 4
                && f.ends_with('c')
                && f[1..].bytes().all(|b| b.is_ascii_alphabetic())
        } else {
            f == "-c" || f == "-command"
        };
        if !runs {
            continue;
        }
        let script = if mode == ShellMode::Posix {
            rest.get(i + 1).map(|w| w.w.clone()).unwrap_or_default()
        } else {
            rest[i + 1..]
                .iter()
                .map(|w| w.w.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        if !script.is_empty() && depth < MAX_DEPTH {
            let keep_cwd = st.cwd.clone();
            let keep_vars = std::mem::take(&mut st.vars);
            eval_script(&script, mode, st, depth + 1);
            st.cwd = keep_cwd;
            st.vars = keep_vars;
        }
        return true;
    }
    false
}

fn is_duration_token(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() {
        return false;
    }
    let last = *b.last().unwrap();
    let digits = if matches!(last, b's' | b'm' | b'h' | b'd') {
        &b[..b.len() - 1]
    } else {
        b
    };
    !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
}

fn eval_command(items: &[LexItem], st: &mut ShellState, depth: usize, piped: bool) {
    if items.iter().all(|it| matches!(it, LexItem::Word(_))) {
        let plain_words: Vec<Word> = items
            .iter()
            .filter_map(|it| match it {
                LexItem::Word(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        if try_declare(&plain_words, st, piped) {
            return;
        }
    }

    let mut expanded_items: Vec<LexItem> = Vec::with_capacity(items.len());
    for it in items {
        match it {
            LexItem::Word(w) => {
                for ew in expand_word(w, st) {
                    expanded_items.push(LexItem::Word(ew));
                }
            }
            other => expanded_items.push(other.clone()),
        }
    }

    let mut words: Vec<Word> = Vec::new();
    let mut i = 0usize;
    while i < expanded_items.len() {
        match &expanded_items[i] {
            LexItem::Word(w) => words.push(w.clone()),
            LexItem::Redir(kind) => {
                if let Some(LexItem::Word(target)) = expanded_items.get(i + 1) {
                    match kind {
                        RedirKind::Write => {
                            touch_certain(target, st, DiskKind::File, "write");
                        }
                        RedirKind::Read => {
                            touch_existing(target, st, "read", None);
                        }
                        RedirKind::Text => {}
                    }
                    i += 1;
                }
            }
            LexItem::Sep { .. } => {}
        }
        i += 1;
    }

    let mut at = 0usize;
    for _ in 0..8 {
        if at >= words.len() {
            break;
        }
        let word = &words[at];
        if is_posix_assign(word) {
            at += 1;
            continue;
        }
        if word.w.starts_with('$')
            && words
                .get(at + 1)
                .is_some_and(|n| matches!(n.w.as_str(), "=" | "+=" | "-="))
        {
            at += 2;
            continue;
        }
        let wrapper = cmd_name_of(word);
        if !is_wrapper(&wrapper) || word.q0 {
            break;
        }
        at += 1;
        while at < words.len()
            && (is_flag(&words[at])
                || is_duration_token(&words[at].w)
                || (wrapper == "env" && is_posix_assign(&words[at])))
        {
            at += 1;
        }
    }
    if at >= words.len() {
        return;
    }
    let rest = &words[at..];
    let head = &rest[0];
    if head.dyn_val || head.w.contains(['$', '`']) {
        return;
    }
    if st.mode == ShellMode::PowerShell && head.q0 && !head.call {
        for w in rest.iter().take(MAX_LOOSE) {
            if is_path_like(&w.w) {
                touch_existing(w, st, "unknown", None);
            }
        }
        return;
    }
    let name = cmd_name_of(head);
    if head.w.contains(['/', '\\']) {
        if let Some(target) = locate(head, st, None, false) {
            let starts_abs = head.w.starts_with(['/', '\\', '~', '%'])
                || (head.w.len() >= 2
                    && head.w.as_bytes()[0].is_ascii_alphabetic()
                    && head.w.as_bytes()[1] == b':');
            let near = !starts_abs
                || st
                    .root
                    .as_deref()
                    .is_some_and(|r| upath::path_inside(&target.abs, r));
            if !target.glob && near && st.disk.kind_at(&target.abs) == Some(DiskKind::File) {
                st.add(target.abs, DiskKind::File, "read");
            }
        }
    }
    if is_text_cmd(&name) {
        return;
    }
    if is_cd_cmd(&name) {
        eval_cd(rest, st);
        return;
    }
    if name == "popd" || name == "pop-location" {
        st.cwd = None;
        return;
    }
    if shell_mode_of(&name).is_some() && eval_inner_shell(rest, &name, st, depth) {
        return;
    }
    if name == "git" {
        eval_git(rest, st);
        return;
    }
    if let Some(sp) = cmd_spec(&name) {
        eval_known(&sp, rest, st);
    } else {
        eval_other(rest, &name, st);
    }
}

fn piped_ps_values(segment: &[LexItem], st: &ShellState) -> Option<Vec<String>> {
    if !segment.iter().all(|it| matches!(it, LexItem::Word(_))) {
        return None;
    }
    let words: Vec<Word> = segment
        .iter()
        .filter_map(|it| match it {
            LexItem::Word(w) => Some(w.clone()),
            _ => None,
        })
        .collect();
    let list = if words.len() > 2
        && parse_ps_var_name(&words[0].w).is_some()
        && words[1].w == "="
        && !words[1].q
    {
        &words[2..]
    } else {
        &words[..]
    };
    if is_ps_value_list(list) {
        values_of(list, st)
    } else {
        None
    }
}

fn eval_script(text: &str, mode: ShellMode, st: &mut ShellState, depth: usize) {
    let mut nested = Vec::new();
    let prev_mode = st.mode;
    st.mode = mode;
    let items = lex(text, mode, &mut nested);
    let mut segment: Vec<LexItem> = Vec::new();
    for item in items {
        match item {
            LexItem::Sep { pipe, plain } => {
                let given = if mode == ShellMode::PowerShell && plain {
                    piped_ps_values(&segment, st)
                } else {
                    None
                };
                let skip_value_list = given.is_some()
                    && segment.iter().all(|it| matches!(it, LexItem::Word(_)))
                    && is_ps_value_list(
                        &segment
                            .iter()
                            .filter_map(|it| match it {
                                LexItem::Word(w) => Some(w.clone()),
                                _ => None,
                            })
                            .collect::<Vec<_>>(),
                    );
                if !segment.is_empty() && !skip_value_list {
                    eval_command(&segment, st, depth, pipe);
                }
                if mode == ShellMode::PowerShell && pipe {
                    st.set_var("_", given);
                }
                segment.clear();
            }
            other => segment.push(other),
        }
    }
    if !segment.is_empty() {
        eval_command(&segment, st, depth, false);
    }
    if depth < MAX_DEPTH {
        for inside in nested {
            let keep_cwd = st.cwd.clone();
            let keep_vars = st.vars.clone();
            eval_script(&inside, mode, st, depth + 1);
            st.cwd = keep_cwd;
            st.vars = keep_vars;
        }
    }
    st.mode = prev_mode;
}

/// Extracts file/directory resource touches from a shell command string using `cwd` as both working
/// directory and workspace root.
#[allow(dead_code)]
pub(crate) fn extract_shell_touches(cmd: &str, cwd: Option<&Path>) -> Vec<ResourceTouch> {
    extract_shell_touches_in(cmd, cwd, cwd, None)
}

/// Extracts file/directory resource touches from a shell command string with explicit working
/// directory, workspace root, and optional shell flavour (`"posix"` or `"powershell"`).
pub(crate) fn extract_shell_touches_in(
    cmd: &str,
    cwd: Option<&Path>,
    root: Option<&Path>,
    shell: Option<&str>,
) -> Vec<ResourceTouch> {
    if cmd.trim().is_empty() {
        return Vec::new();
    }
    let Some(cwd_path) = cwd else {
        return Vec::new();
    };
    let cwd_norm = upath::normalize_lexical(&upath::strip_verbatim(cwd_path));
    if !is_local_abs_path(&cwd_norm) {
        return Vec::new();
    }
    let root_norm = root
        .map(|r| upath::normalize_lexical(&upath::strip_verbatim(r)))
        .filter(|r| is_local_abs_path(r));
    let mode = match shell {
        Some("posix") => ShellMode::Posix,
        Some("powershell") => ShellMode::PowerShell,
        _ if cfg!(windows) => ShellMode::PowerShell,
        _ => ShellMode::Posix,
    };
    let mut st = ShellState::new(cwd_norm.clone(), root_norm.clone(), mode);
    if st.disk.kind_at(&cwd_norm) != Some(DiskKind::Dir) {
        return Vec::new();
    }
    let clipped = if cmd.len() > MAX_COMMAND_BYTES {
        &cmd[..floor_char_boundary(cmd, MAX_COMMAND_BYTES)]
    } else {
        cmd
    };
    eval_script(clipped, mode, &mut st, 0);

    st.found
        .into_iter()
        .map(|(_, touch)| {
            let (target, outside_workspace) =
                format_display_path(&touch.path, root_norm.as_deref());
            ResourceTouch {
                kind: touch.kind.as_str(),
                op: touch.op,
                target,
                abs_path: Some(upath::forward(&touch.path)),
                outside_workspace,
                server: None,
            }
        })
        .collect()
}

// ---------- Structured tool argument extraction ----------

fn tool_key(name: &str) -> String {
    name.bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| (b as char).to_ascii_lowercase())
        .collect()
}

fn clean_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_URL_BYTES
        || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return None;
    }
    let (scheme, rest) = if let Some(r) = trimmed
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("http://"))
        .map(|_| &trimmed[7..])
    {
        ("http://", r)
    } else {
        let r = trimmed
            .get(..8)
            .filter(|s| s.eq_ignore_ascii_case("https://"))
            .map(|_| &trimmed[8..])?;
        ("https://", r)
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let path_end = rest.find(['?', '#']).unwrap_or(rest.len());
    let path = &rest[authority_end..path_end];
    let mut out = format!("{scheme}{authority}{path}");
    if out.len() > 400 {
        let cut = floor_char_boundary(&out, 400);
        out.truncate(cut);
    }
    Some(out)
}

fn uri_scheme(raw: &str) -> Option<String> {
    let (scheme, _) = raw.split_once(':')?;
    let b = scheme.as_bytes();
    if b.len() < 2 || b.len() > 32 || !b[0].is_ascii_alphabetic() {
        return None;
    }
    if b.iter()
        .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
    {
        Some(scheme.to_ascii_lowercase())
    } else {
        None
    }
}

fn mcp_server_name(tool: &str) -> Option<&str> {
    let (server, method) = tool.strip_prefix("mcp__")?.split_once("__")?;
    (!server.trim().is_empty() && !method.trim().is_empty()).then_some(server.trim())
}

fn str_field<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str).map(str::trim) {
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn resolve_tool_path(raw: &str, cwd: Option<&Path>, root: Option<&Path>) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_PATH_BYTES
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return None;
    }
    let home = upath::user_home();
    let expanded = expand_home(trimmed, home.as_deref())?;
    let p = PathBuf::from(&expanded);
    if upath::is_unc_path(&p) || is_host_device_or_pseudo(&expanded) {
        return None;
    }
    let abs = if p.is_absolute() {
        upath::normalize_lexical(&upath::strip_verbatim(&p))
    } else {
        let base = cwd.or(root)?;
        upath::normalize_lexical(&upath::strip_verbatim(base).join(p))
    };
    is_local_abs_path(&abs).then_some(abs)
}

fn push_touch_dedup(out: &mut Vec<ResourceTouch>, touch: ResourceTouch) {
    if out.len() >= MAX_TOUCHES {
        return;
    }
    if let Some(existing) = out
        .iter_mut()
        .find(|t| t.kind == touch.kind && t.target == touch.target && t.server == touch.server)
    {
        if op_rank(touch.op) > op_rank(existing.op) {
            existing.op = touch.op;
        }
        return;
    }
    out.push(touch);
}

fn push_path_touch(
    out: &mut Vec<ResourceTouch>,
    disk: &mut DiskProbe,
    abs: PathBuf,
    default_kind: DiskKind,
    op: &'static str,
    root: Option<&Path>,
) {
    let kind = disk.kind_at(&abs).unwrap_or(default_kind);
    let (target, outside_workspace) = format_display_path(&abs, root);
    push_touch_dedup(
        out,
        ResourceTouch {
            kind: kind.as_str(),
            op,
            target,
            abs_path: Some(upath::forward(&abs)),
            outside_workspace,
            server: None,
        },
    );
}

fn extract_patch_paths(patch: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for line in patch.lines() {
        for prefix in [
            "*** Add File: ",
            "*** Update File: ",
            "*** Delete File: ",
            "*** Move to: ",
        ] {
            if let Some(rest) = line.strip_prefix(prefix) {
                let p = rest.trim();
                if !p.is_empty() {
                    out.push(p);
                }
            }
        }
    }
    out
}

fn scan_generic_arg_paths(
    input: &Value,
    skip_keys: &[&str],
    disk: &mut DiskProbe,
) -> Vec<(PathBuf, DiskKind)> {
    let Some(map) = input.as_object() else {
        return Vec::new();
    };
    let home = upath::user_home();
    let mut left = MAX_ARG_VALUES;
    let mut seen: HashSet<String> = HashSet::new();
    let mut found: Vec<(PathBuf, DiskKind)> = Vec::new();

    fn walk(
        v: &Value,
        depth: usize,
        left: &mut usize,
        disk: &mut DiskProbe,
        home: Option<&Path>,
        seen: &mut HashSet<String>,
        found: &mut Vec<(PathBuf, DiskKind)>,
    ) {
        if *left == 0 || found.len() >= MAX_ARG_FOUND {
            return;
        }
        *left -= 1;
        match v {
            Value::String(s) => {
                if s.is_empty() || s.len() > MAX_PATH_BYTES {
                    return;
                }
                let p = Path::new(s);
                if !is_local_abs_path(p) || is_host_device_or_pseudo(s) {
                    return;
                }
                let abs = upath::normalize_lexical(&upath::strip_verbatim(p));
                if is_fs_root(&abs) {
                    return;
                }
                if let Some(h) = home {
                    if upath::norm_key(&abs) == upath::norm_key(h) {
                        return;
                    }
                }
                if let Some(kind) = disk.kind_at(&abs) {
                    let key = upath::norm_key(&abs);
                    if seen.insert(key) {
                        found.push((abs, kind));
                    }
                }
            }
            Value::Array(items) if depth < MAX_ARG_DEPTH => {
                for item in items {
                    if *left == 0 || found.len() >= MAX_ARG_FOUND {
                        break;
                    }
                    walk(item, depth + 1, left, disk, home, seen, found);
                }
            }
            Value::Object(obj) if depth < MAX_ARG_DEPTH => {
                for val in obj.values() {
                    if *left == 0 || found.len() >= MAX_ARG_FOUND {
                        break;
                    }
                    walk(val, depth + 1, left, disk, home, seen, found);
                }
            }
            _ => {}
        }
    }

    for (k, v) in map {
        if skip_keys.contains(&k.as_str()) {
            continue;
        }
        if left == 0 || found.len() >= MAX_ARG_FOUND {
            break;
        }
        walk(v, 0, &mut left, disk, home.as_deref(), &mut seen, &mut found);
    }
    found
}

/// Extracts resource touches from a structured tool call's name and JSON input using `cwd` as both
/// working directory and workspace root.
#[allow(dead_code)]
pub(crate) fn extract_arg_touches(
    tool: &str,
    input: &Value,
    cwd: Option<&Path>,
) -> Vec<ResourceTouch> {
    extract_arg_touches_in(tool, input, cwd, cwd, None)
}

/// Extracts resource touches from a structured tool call's name and JSON input with explicit working
/// directory, workspace root, and optional MCP server name.
pub(crate) fn extract_arg_touches_in(
    tool: &str,
    input: &Value,
    cwd: Option<&Path>,
    root: Option<&Path>,
    server: Option<&str>,
) -> Vec<ResourceTouch> {
    let key = tool_key(tool);
    let mut out = Vec::new();
    let mut disk = DiskProbe::new();
    let mcp_srv = server.or_else(|| mcp_server_name(tool));

    // 1. Shell commands
    if matches!(
        key.as_str(),
        "bash"
            | "powershell"
            | "runcommand"
            | "runterminalcommand"
            | "execcommand"
            | "shellcommand"
            | "shell"
            | "commandexecution"
            | "localshellcall"
            | "runshellcommand"
    ) {
        let cmd = match input {
            Value::String(_) | Value::Array(_) => command_line_from_value(input),
            Value::Object(_) => ["command", "CommandLine", "cmd"]
                .iter()
                .find_map(|k| input.get(*k).and_then(command_line_from_value)),
            _ => None,
        };
        let cmd_cwd = input
            .as_object()
            .and_then(|_| str_field(input, &["cwd", "Cwd", "dir_path", "workdir"]))
            .and_then(|c| resolve_tool_path(c, cwd, root));
        let shell_flavour = match key.as_str() {
            "bash" => Some("posix"),
            "powershell" => Some("powershell"),
            _ => None,
        };
        if let Some(line) = cmd {
            return extract_shell_touches_in(
                &line,
                cmd_cwd.as_deref().or(cwd),
                root.or(cwd),
                shell_flavour,
            );
        }
        return out;
    }

    // 2. Patch tools (Codex apply_patch / FileChange)
    if matches!(key.as_str(), "applypatch" | "filechange") {
        let patch_str = input.as_str().or_else(|| {
            str_field(input, &["input", "patch", "diff"])
        });
        if let Some(patch) = patch_str {
            for rel in extract_patch_paths(patch) {
                if let Some(abs) = resolve_tool_path(rel, cwd, root) {
                    push_path_touch(&mut out, &mut disk, abs, DiskKind::File, "write", root);
                }
            }
        }
        if let Some(changes) = input.get("changes") {
            match changes {
                Value::Object(map) => {
                    for (p, ch) in map {
                        if let Some(abs) = resolve_tool_path(p, cwd, root) {
                            push_path_touch(&mut out, &mut disk, abs, DiskKind::File, "write", root);
                        }
                        if let Some(mv) = str_field(ch, &["move_path", "movePath"]) {
                            if let Some(abs) = resolve_tool_path(mv, cwd, root) {
                                push_path_touch(&mut out, &mut disk, abs, DiskKind::File, "write", root);
                            }
                        }
                    }
                }
                Value::Array(items) => {
                    for item in items {
                        if let Some(p) = str_field(item, &["path", "file_path"]) {
                            if let Some(abs) = resolve_tool_path(p, cwd, root) {
                                push_path_touch(&mut out, &mut disk, abs, DiskKind::File, "write", root);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        return out;
    }

    // 3. Dedicated file read tools
    if matches!(
        key.as_str(),
        "read"
            | "readfile"
            | "viewfile"
            | "viewfileoutline"
            | "viewcodeitem"
            | "notebookread"
    ) {
        if let Some(raw) = str_field(
            input,
            &[
                "file_path",
                "Path",
                "AbsolutePath",
                "TargetFile",
                "File",
                "path",
                "notebook_path",
            ],
        ) {
            if let Some(abs) = resolve_tool_path(raw, cwd, root) {
                push_path_touch(&mut out, &mut disk, abs, DiskKind::File, "read", root);
            }
        }
        return out;
    }

    // 4. Dedicated file write/edit/delete tools
    if matches!(
        key.as_str(),
        "write"
            | "edit"
            | "multiedit"
            | "notebookedit"
            | "writefile"
            | "writetofile"
            | "editfile"
            | "replace"
            | "replacefilecontent"
            | "multireplacefilecontent"
            | "deletefile"
    ) {
        if let Some(raw) = str_field(
            input,
            &[
                "file_path",
                "TargetFile",
                "Path",
                "AbsolutePath",
                "path",
                "notebook_path",
            ],
        ) {
            if let Some(abs) = resolve_tool_path(raw, cwd, root) {
                push_path_touch(&mut out, &mut disk, abs, DiskKind::File, "write", root);
            }
        }
        return out;
    }

    // 5. Search & directory listing tools
    if matches!(
        key.as_str(),
        "grep"
            | "grepsearch"
            | "glob"
            | "findbyname"
            | "ls"
            | "listdir"
            | "findfiles"
            | "ripgrep"
    ) {
        if let Some(raw) = str_field(
            input,
            &[
                "path",
                "SearchPath",
                "SearchDirectory",
                "DirectoryPath",
                "dir_path",
                "directory",
            ],
        ) {
            if let Some(abs) = resolve_tool_path(raw, cwd, root) {
                push_path_touch(&mut out, &mut disk, abs, DiskKind::Dir, "search", root);
            }
        } else if let Some(q) = str_field(input, &["pattern", "Query", "query", "Pattern"]) {
            let safe = crate::util::redact::redact_text(&crate::util::text::one_line(q, 120));
            if !safe.is_empty() {
                push_touch_dedup(
                    &mut out,
                    ResourceTouch {
                        kind: "search",
                        op: "search",
                        target: safe,
                        abs_path: None,
                        outside_workspace: false,
                        server: None,
                    },
                );
            }
        }
        return out;
    }

    // 6. Web fetch / search tools
    if matches!(
        key.as_str(),
        "webfetch"
            | "readurlcontent"
            | "fetchurl"
            | "websearch"
            | "searchweb"
            | "googlewebsearch"
            | "searchquery"
            | "websearchcall"
    ) {
        if let Some(raw_url) = str_field(input, &["url", "Url", "URL", "uri"]) {
            if let Some(clean) = clean_http_url(raw_url) {
                push_touch_dedup(
                    &mut out,
                    ResourceTouch {
                        kind: "url",
                        op: "read",
                        target: clean,
                        abs_path: None,
                        outside_workspace: false,
                        server: None,
                    },
                );
            }
        }
        if out.is_empty() {
            if let Some(q) = str_field(input, &["query", "Query", "search_query"]) {
                let safe = crate::util::redact::redact_text(&crate::util::text::one_line(q, 120));
                if !safe.is_empty() {
                    push_touch_dedup(
                        &mut out,
                        ResourceTouch {
                            kind: "search",
                            op: "search",
                            target: safe,
                            abs_path: None,
                            outside_workspace: false,
                            server: None,
                        },
                    );
                }
            }
        }
        return out;
    }

    // 7. Generic / MCP tool argument extraction (path, file_path, url, uri + local disk walk)
    const NAMED: &[&str] = &["path", "file_path", "url", "uri"];
    for k in ["path", "file_path"] {
        if let Some(raw) = input.get(k).and_then(Value::as_str) {
            if raw.len() <= MAX_PATH_BYTES && Path::new(raw).is_absolute() && !raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
                if let Some(abs) = resolve_tool_path(raw, cwd, root) {
                    push_path_touch(&mut out, &mut disk, abs, DiskKind::File, "unknown", root);
                }
            }
        }
    }
    if let Some(raw_url) = input.get("url").and_then(Value::as_str) {
        if let Some(clean) = clean_http_url(raw_url) {
            push_touch_dedup(
                &mut out,
                ResourceTouch {
                    kind: "url",
                    op: "unknown",
                    target: clean,
                    abs_path: None,
                    outside_workspace: false,
                    server: mcp_srv.map(str::to_owned),
                },
            );
        }
    }
    if let Some(raw_uri) = input.get("uri").and_then(Value::as_str) {
        if let Some(clean) = clean_http_url(raw_uri) {
            push_touch_dedup(
                &mut out,
                ResourceTouch {
                    kind: "url",
                    op: "unknown",
                    target: clean,
                    abs_path: None,
                    outside_workspace: false,
                    server: mcp_srv.map(str::to_owned),
                },
            );
        } else if !Path::new(raw_uri).is_absolute() {
            if let Some(scheme) = uri_scheme(raw_uri) {
                push_touch_dedup(
                    &mut out,
                    ResourceTouch {
                        kind: "mcp-resource",
                        op: "unknown",
                        target: scheme,
                        abs_path: None,
                        outside_workspace: false,
                        server: mcp_srv.map(str::to_owned),
                    },
                );
            }
        }
    }
    for (abs, kind) in scan_generic_arg_paths(input, NAMED, &mut disk) {
        push_path_touch(&mut out, &mut disk, abs, kind, "unknown", root);
    }

    out
}

// ---------- Instruction file extraction ----------

fn valid_instruction_path(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_PATH_BYTES
        && !raw.bytes().any(|b| b < 0x20 || b == 0x7f)
        && is_local_abs_path(Path::new(raw))
}

fn push_instruction(out: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str) {
    if out.len() >= MAX_INSTRUCTIONS || !valid_instruction_path(raw) {
        return;
    }
    let norm = upath::normalize_lexical(&upath::strip_verbatim(Path::new(raw)));
    let key = upath::norm_key(&norm);
    if seen.insert(key) {
        out.push(upath::forward(&norm));
    }
}

fn scan_instruction_lines(text: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
    for line in text.lines() {
        if out.len() >= MAX_INSTRUCTIONS {
            break;
        }
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        // Claude Code instruction attachment record
        if trimmed.contains("\"instructions\"") {
            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                if v.get("type").and_then(Value::as_str) == Some("attachment")
                    && v.get("isSidechain").and_then(Value::as_bool) != Some(true)
                {
                    if let Some(att) = v.get("attachment").filter(|a| {
                        a.get("type").and_then(Value::as_str) == Some("instructions")
                    }) {
                        if let Some(files) = att.get("files").and_then(Value::as_array) {
                            for f in files.iter().take(MAX_INSTRUCTIONS) {
                                if let Some(p) = f.get("path").and_then(Value::as_str) {
                                    push_instruction(out, seen, p);
                                }
                            }
                        }
                    }
                }
            }
        }
        // Codex `# AGENTS.md instructions for <dir>`
        if trimmed.contains("AGENTS.md instructions for ") {
            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                let text_body = v
                    .get("payload")
                    .and_then(|p| p.get("content"))
                    .and_then(|c| match c {
                        Value::String(s) => Some(s.clone()),
                        Value::Array(parts) => Some(
                            parts
                                .iter()
                                .filter_map(|p| p.get("text").and_then(Value::as_str))
                                .collect::<Vec<_>>()
                                .join("\n"),
                        ),
                        _ => None,
                    });
                if let Some(body) = text_body {
                    for l in body.lines().take(5) {
                        if let Some(dir_str) =
                            l.trim().strip_prefix("# AGENTS.md instructions for ")
                        {
                            let dir = Path::new(dir_str.trim());
                            if is_local_abs_path(dir) {
                                let candidate = dir.join("AGENTS.md");
                                if !upath::is_symlink_or_reparse(&candidate) && candidate.is_file()
                                {
                                    push_instruction(
                                        out,
                                        seen,
                                        &candidate.to_string_lossy(),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Detects loaded instruction files (`CLAUDE.md`, `AGENTS.md`, memory files) referenced by a
/// session transcript safely without following symlinks or probing UNC shares.
pub(crate) fn extract_instruction_files(transcript_path: &Path) -> Vec<String> {
    if !is_local_abs_path(transcript_path) || upath::is_symlink_or_reparse(transcript_path) {
        return Vec::new();
    }
    let Ok(meta) = fs::symlink_metadata(transcript_path) else {
        return Vec::new();
    };
    if !meta.is_file() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // 1. Read bounded head (and tail if larger) of transcript JSONL
    if let Ok(mut file) = File::open(transcript_path) {
        let len = meta.len();
        let head_cap = (INSTRUCTION_WINDOW_BYTES as u64).min(len) as usize;
        let mut head = vec![0u8; head_cap];
        if file.read_exact(&mut head).is_ok() {
            let text = String::from_utf8_lossy(&head);
            scan_instruction_lines(&text, &mut out, &mut seen);
        }
        if len > INSTRUCTION_WINDOW_BYTES as u64 && out.len() < MAX_INSTRUCTIONS {
            let start = len.saturating_sub(INSTRUCTION_WINDOW_BYTES as u64);
            if file.seek(SeekFrom::Start(start)).is_ok() {
                let mut tail = Vec::new();
                if file
                    .take(INSTRUCTION_WINDOW_BYTES as u64)
                    .read_to_end(&mut tail)
                    .is_ok()
                {
                    let text = String::from_utf8_lossy(&tail);
                    let after_partial = text.find('\n').map_or(text.as_ref(), |p| &text[p + 1..]);
                    scan_instruction_lines(after_partial, &mut out, &mut seen);
                }
            }
        }
    }

    // 2. Grok sibling `prompt_context.json` (`agents_md_files[].file_path`)
    if let Some(dir) = transcript_path.parent() {
        let ctx_path = dir.join("prompt_context.json");
        if !upath::is_symlink_or_reparse(&ctx_path) {
            if let Ok(raw) =
                fsx::read_regular_utf8_capped(&ctx_path, GROK_CONTEXT_MAX_BYTES, "prompt_context")
            {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if let Some(files) = v.get("agents_md_files").and_then(Value::as_array) {
                        for item in files.iter().take(MAX_INSTRUCTIONS) {
                            if let Some(p) = item.get("file_path").and_then(Value::as_str) {
                                push_instruction(&mut out, &mut seen, p);
                            }
                        }
                    }
                }
            }
        }
    }

    out
}

// Keep unused-import-clean across platforms
#[allow(dead_code)]
fn _component_check(_: Component<'_>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shell_touches_handles_reads_writes_redirects_pipes_cd_and_git() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(root.join("README.md"), "# hi\n").unwrap();

        // Read + redirect write + pipe
        let t1 = extract_shell_touches_in(
            "cat src/main.rs | grep main > src/out.txt",
            Some(&root),
            Some(&root),
            Some("posix"),
        );
        assert!(t1
            .iter()
            .any(|t| t.target == "src/main.rs" && t.kind == "file" && t.op == "read"));
        assert!(t1
            .iter()
            .any(|t| t.target == "src/out.txt" && t.kind == "file" && t.op == "write"));

        // cd + relative read
        let t2 = extract_shell_touches_in(
            "cd src && cat main.rs",
            Some(&root),
            Some(&root),
            Some("posix"),
        );
        assert!(t2
            .iter()
            .any(|t| t.target == "src/main.rs" && t.op == "read" && !t.outside_workspace));

        // sed -i upgrades to write; plain sed is read
        let t3 = extract_shell_touches_in(
            "sed -i 's/main/run/' src/main.rs",
            Some(&root),
            Some(&root),
            Some("posix"),
        );
        assert!(t3
            .iter()
            .any(|t| t.target == "src/main.rs" && t.op == "write"));

        // rg searches directory
        let t4 = extract_shell_touches_in(
            "rg 'fn main' src",
            Some(&root),
            Some(&root),
            Some("posix"),
        );
        assert!(t4
            .iter()
            .any(|t| t.target == "src" && t.kind == "dir" && t.op == "search"));

        // mkdir / touch / rm certain targets that don't exist yet
        let t5 = extract_shell_touches_in(
            "mkdir -p src/sub && touch src/new.txt && rm README.md",
            Some(&root),
            Some(&root),
            Some("posix"),
        );
        assert!(t5
            .iter()
            .any(|t| t.target == "src/sub" && t.kind == "dir" && t.op == "write"));
        assert!(t5
            .iter()
            .any(|t| t.target == "src/new.txt" && t.kind == "file" && t.op == "write"));
        assert!(t5
            .iter()
            .any(|t| t.target == "README.md" && t.kind == "file" && t.op == "write"));

        // git diff vs git checkout
        let t6 = extract_shell_touches_in(
            "git diff src/main.rs && git checkout -- README.md",
            Some(&root),
            Some(&root),
            Some("posix"),
        );
        assert!(t6
            .iter()
            .any(|t| t.target == "src/main.rs" && t.op == "read"));
        assert!(t6
            .iter()
            .any(|t| t.target == "README.md" && t.op == "write"));

        // Heredoc content is ignored (not parsed as commands)
        let t7 = extract_shell_touches_in(
            "git commit -m \"$(cat <<'EOF'\nrm README.md\nEOF\n)\"",
            Some(&root),
            Some(&root),
            Some("posix"),
        );
        assert!(!t7.iter().any(|t| t.target == "README.md"));
    }

    #[test]
    fn shell_touches_handles_powershell_and_rejects_unc_and_unknown_vars() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(root.join("notes.txt"), "hello\n").unwrap();

        let ps = extract_shell_touches_in(
            "$f = 'notes.txt'; Get-Content $f; Set-Content -Path 'out.txt' -Value 'hi'",
            Some(&root),
            Some(&root),
            Some("powershell"),
        );
        assert!(ps
            .iter()
            .any(|t| t.target == "notes.txt" && t.op == "read"));
        assert!(ps
            .iter()
            .any(|t| t.target == "out.txt" && t.op == "write"));

        // UNC / network paths and unresolved vars are never touched
        let unc = extract_shell_touches_in(
            r"cat \\server\share\secret.txt $UNKNOWN_VAR/notes.txt",
            Some(&root),
            Some(&root),
            Some("posix"),
        );
        assert!(unc.is_empty());
    }

    #[test]
    fn arg_touches_extracts_files_dirs_urls_mcp_and_outside_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let outside_dir = tempfile::tempdir().unwrap();
        let outside_file = outside_dir.path().canonicalize().unwrap().join("ext.txt");
        fs::write(&outside_file, "x").unwrap();
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::write(root.join("lib/a.rs"), "pub fn a() {}").unwrap();

        let edit = extract_arg_touches_in(
            "Edit",
            &json!({ "file_path": root.join("lib/a.rs").to_string_lossy() }),
            Some(&root),
            Some(&root),
            None,
        );
        assert_eq!(edit.len(), 1);
        assert_eq!(edit[0].kind, "file");
        assert_eq!(edit[0].op, "write");
        assert_eq!(edit[0].target, "lib/a.rs");
        assert!(!edit[0].outside_workspace);

        let web = extract_arg_touches_in(
            "WebFetch",
            &json!({ "url": "https://example.com/docs?token=secret#top" }),
            Some(&root),
            Some(&root),
            None,
        );
        assert_eq!(web.len(), 1);
        assert_eq!(web[0].kind, "url");
        assert_eq!(web[0].target, "https://example.com/docs");

        // Embedded URL credentials rejected
        let bad_web = extract_arg_touches_in(
            "WebFetch",
            &json!({ "url": "https://user:pass@example.com/docs" }),
            Some(&root),
            Some(&root),
            None,
        );
        assert!(bad_web.is_empty());

        let mcp = extract_arg_touches_in(
            "mcp__postgres__query",
            &json!({
                "uri": "postgres://db/table",
                "extra_file": outside_file.to_string_lossy()
            }),
            Some(&root),
            Some(&root),
            None,
        );
        assert!(mcp.iter().any(|t| {
            t.kind == "mcp-resource"
                && t.target == "postgres"
                && t.server.as_deref() == Some("postgres")
        }));
        assert!(mcp
            .iter()
            .any(|t| t.kind == "file" && t.outside_workspace && t.abs_path.is_some()));

        let patch = extract_arg_touches_in(
            "apply_patch",
            &json!("*** Begin Patch\n*** Update File: lib/a.rs\n@@\n-pub fn a() {}\n+pub fn a() { 1; }\n*** End Patch"),
            Some(&root),
            Some(&root),
            None,
        );
        assert_eq!(patch.len(), 1);
        assert_eq!(patch[0].target, "lib/a.rs");
        assert_eq!(patch[0].op, "write");
    }

    #[test]
    fn instruction_files_reads_claude_and_grok_safely() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let claude_md = dir.join("CLAUDE.md");
        let agents_md = dir.join("AGENTS.md");
        fs::write(&claude_md, "# rules").unwrap();
        fs::write(&agents_md, "# agents").unwrap();

        let transcript = dir.join("session.jsonl");
        let line = json!({
            "type": "attachment",
            "attachment": {
                "type": "instructions",
                "files": [
                    { "path": claude_md.to_string_lossy() },
                    { "path": "\\\\remote\\share\\bad.md" }
                ]
            }
        });
        fs::write(&transcript, format!("{line}\n")).unwrap();
        fs::write(
            dir.join("prompt_context.json"),
            serde_json::to_vec(&json!({
                "agents_md_files": [
                    { "file_path": agents_md.to_string_lossy() }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let found = extract_instruction_files(&transcript);
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|p| p.ends_with("CLAUDE.md")));
        assert!(found.iter().any(|p| p.ends_with("AGENTS.md")));
    }

    #[test]
    fn shell_and_arg_touches_cover_nested_shells_cp_dest_and_agy_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("dest")).unwrap();
        fs::write(root.join("src/a.rs"), "fn a() {}").unwrap();

        // Nested bash -c + cp into directory resolves destination filename
        let nested = extract_shell_touches_in(
            "bash -c 'cp src/a.rs dest'",
            Some(&root),
            Some(&root),
            Some("posix"),
        );
        assert!(nested
            .iter()
            .any(|t| t.target == "src/a.rs" && t.op == "read"));
        assert!(nested
            .iter()
            .any(|t| t.target == "dest/a.rs" && t.op == "write"));

        // Array command line + Antigravity tools
        let arr_cmd = extract_arg_touches_in(
            "CommandExecution",
            &json!({ "command": ["bash", "-lc", "cat src/a.rs"] }),
            Some(&root),
            Some(&root),
            None,
        );
        assert!(arr_cmd
            .iter()
            .any(|t| t.target == "src/a.rs" && t.op == "read"));

        let agy_edit = extract_arg_touches(
            "replace_file_content",
            &json!({ "TargetFile": root.join("src/a.rs").to_string_lossy() }),
            Some(&root),
        );
        assert_eq!(agy_edit.len(), 1);
        assert_eq!(agy_edit[0].target, "src/a.rs");
        assert_eq!(agy_edit[0].op, "write");

        let direct_shell = extract_shell_touches("cat src/a.rs", Some(&root));
        assert!(direct_shell.iter().any(|t| t.target == "src/a.rs"));
    }

    #[test]
    fn shell_touches_never_panics_on_multibyte_utf8_truncation_or_escapes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/a.rs"), "fn a() {}").unwrap();

        // Exact clipped-hook regression (`"prof…"` straddles `$HOME` len 5)
        let clipped = extract_shell_touches_in(
            "rg -n \"x\" src/ && echo \"=== prof…",
            Some(&root),
            Some(&root),
            Some("posix"),
        );
        assert!(clipped.iter().any(|t| t.target == "src" && t.op == "search"));

        // Multi-byte UTF-8 straddling every home prefix length & PowerShell backtick escapes
        for cmd in [
            "cat … a… ab… abc… prof… $HOM… %HOM… src/a.rs",
            "Get-Content `… \"`…\" src/a.rs",
            "echo \"café…\" > src/out.txt",
        ] {
            for mode in [Some("posix"), Some("powershell")] {
                let _ = extract_shell_touches_in(cmd, Some(&root), Some(&root), mode);
            }
        }
    }
}
