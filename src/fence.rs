//! Worktree fast-forward fence, F185 Safe Bypass guardrail (`ENTOMATICA_BYPASS_GUARD=1`), and
//! F185 repeating-call circuit breaker.
//!
//! Adapted from `mainCheckoutViolation`, `parseGitInvocation`, `splitBypassSegments`,
//! `unwrapPrefix`, `moved`, `resolvePath`, `isMainCheckoutPath`, `bypassHazard`,
//! `isCatastrophicDeleteTarget`, `isSecretReadPath`, and `gitVerb` in `hook/agent-fence.js`, plus
//! `repeatStopCheck` in `src/loop-breaker.ts` in r-spring/entomatical `development/entomatica` at
//! 1a7e7f0 (GNU GPL version 3, LICENSE).
use crate::util::{path::{forward, plain_path, user_home}, text::parse_bool_pref};
use serde_json::{json, Value};
use std::path::Path;

pub const GUARD_ENV: &str = "ENTOMATICA_BYPASS_GUARD";
pub const GUARD_PREF: &str = "ui.bypass_guard";
pub const REPEAT_PREF: &str = "ui.repeat_stop_after";

const MAX_RECURSION: u8 = 8;
const REFUSED: [&str; 17] = ["commit", "stash", "reset", "checkout", "switch", "restore", "clean", "rebase", "cherry-pick", "revert", "add", "rm", "mv", "pull", "apply", "am", "update-ref"];
const WITH_VALUE: [&str; 7] = ["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env", "--super-prefix"];
const WRAPPERS: [&str; 8] = ["env", "command", "sudo", "nohup", "time", "nice", "builtin", "&"];
const MOVES: [&str; 6] = ["cd", "pushd", "sl", "chdir", "set-location", "push-location"];
const FETCHERS: [&str; 8] = ["curl", "curl.exe", "wget", "wget.exe", "irm", "invoke-restmethod", "iwr", "invoke-webrequest"];
const SHELLS: [&str; 16] = ["sh", "bash", "zsh", "dash", "ksh", "fish", "ash", "pwsh", "pwsh.exe", "powershell", "powershell.exe", "cmd", "cmd.exe", "iex", "invoke-expression", "eval"];
const PS_REMOVE: [&str; 6] = ["remove-item", "ri", "del", "erase", "rd", "rmdir"];
const READERS: [&str; 15] = ["cat", "head", "tail", "less", "more", "bat", "tac", "nl", "od", "xxd", "strings", "base64", "get-content", "gc", "type"];
const SEARCHERS: [&str; 4] = ["grep", "rg", "sed", "awk"];
const READ_VALUE_FLAGS: [&str; 8] = ["--bytes", "--lines", "-tail", "-totalcount", "-head", "-encoding", "-delimiter", "-readcount"];
const SEARCH_VALUE_FLAGS: [&str; 16] = ["-e", "--regexp", "-f", "--file", "-m", "--max-count", "-A", "-B", "-C", "--after-context", "--before-context", "--context", "-g", "--glob", "-t", "--type"];
const PUSH_VALUE_FLAGS: [&str; 5] = ["-o", "--push-option", "--receive-pack", "--exec", "--repo"];

struct Segment { words: Vec<String>, raw: String, piped: bool }
#[derive(Default)]
struct Split { out: Vec<Segment>, words: Vec<String>, word: String, raw: String, piped: bool }

impl Split {
    fn end_word(&mut self) { if !self.word.is_empty() { self.words.push(std::mem::take(&mut self.word)); } }
    fn end_segment(&mut self, pipe: bool) {
        self.end_word();
        let (words, raw) = (std::mem::take(&mut self.words), std::mem::take(&mut self.raw));
        let piped = std::mem::replace(&mut self.piped, pipe);
        if !words.is_empty() || !raw.trim().is_empty() { self.out.push(Segment { words, raw: raw.trim().to_owned(), piped }); }
    }
}

fn segments(command: &str) -> Vec<Segment> {
    let chars: Vec<char> = command.chars().collect();
    let (mut s, mut quote, mut at) = (Split::default(), None, 0);
    while at < chars.len() {
        let (ch, next) = (chars[at], chars.get(at + 1).copied().unwrap_or('\0'));
        at += 1;
        if let Some(open) = quote {
            s.word.push(ch);
            s.raw.push(ch);
            if ch == open {
                quote = None;
            } else if open == '"' && ch == '\\' && (next == '"' || next == '\\') {
                let ends_path = next == '"' && chars.get(at + 1).copied().is_none_or(|c| c.is_whitespace() || ";|&)}".contains(c));
                if !ends_path { s.word.push(next); s.raw.push(next); at += 1; }
            }
            continue;
        }
        match ch {
            '"' | '\'' => { quote = Some(ch); s.word.push(ch); s.raw.push(ch); }
            '\r' if next == '\n' => { s.end_segment(false); at += 1; }
            ';' | '\n' => s.end_segment(false),
            '&' if next == '&' => { s.end_segment(false); at += 1; }
            '|' if next == '|' => { s.end_segment(false); at += 1; }
            '|' => s.end_segment(true),
            ' ' | '\t' => { s.end_word(); s.raw.push(ch); }
            _ => { s.word.push(ch); s.raw.push(ch); }
        }
    }
    s.end_segment(false);
    s.out
}

/// Removes balanced shell quotes (`"` and `'`) anywhere inside a token, catching tricks like `.e""nv` or `r'm'`.
fn unquote(w: &str) -> String {
    let chars: Vec<char> = w.trim().chars().collect();
    let (mut out, mut quote, mut i) = (String::with_capacity(chars.len()), None::<char>, 0);
    while i < chars.len() {
        let ch = chars[i];
        i += 1;
        match quote {
            Some(q) if ch == q => { quote = None; }
            Some('"') if ch == '\\' && i < chars.len() && matches!(chars[i], '"' | '\\' | '$' | '`') => {
                // Keep trailing `\` before closing quote in Windows paths like `"C:\dir\"`.
                if chars[i] == '"' && i + 1 == chars.len() {
                    out.push('\\');
                    quote = None;
                    i += 1;
                } else {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            Some(_) => out.push(ch),
            None if ch == '"' || ch == '\'' => { quote = Some(ch); }
            None => out.push(ch),
        }
    }
    out.trim().to_owned()
}

fn bare(w: &str) -> &str { w.trim_matches(['"', '\'']).trim() }
fn base_name(w: &str) -> String { unquote(w).rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase() }

/// Extracts unquoted command substitutions (`$(...)` and `` `...` ``) outside single quotes.
fn extract_substitutions(command: &str) -> Vec<String> {
    let chars: Vec<char> = command.chars().collect();
    let (mut out, mut i, mut in_single, mut in_double) = (Vec::new(), 0, false, false);
    while i < chars.len() {
        let ch = chars[i];
        if in_single {
            if ch == '\'' { in_single = false; }
            i += 1;
            continue;
        }
        if ch == '\\' && i + 1 < chars.len() { i += 2; continue; }
        if !in_double && ch == '\'' { in_single = true; i += 1; continue; }
        if ch == '"' { in_double = !in_double; i += 1; continue; }
        if ch == '$' && chars.get(i + 1) == Some(&'(') {
            i += 2;
            let start = i;
            let (mut depth, mut sq, mut dq) = (1usize, false, false);
            while i < chars.len() && depth > 0 {
                let c = chars[i];
                if sq { if c == '\'' { sq = false; } }
                else if dq { if c == '\\' && i + 1 < chars.len() { i += 1; } else if c == '"' { dq = false; } }
                else {
                    match c {
                        '\'' => sq = true,
                        '"' => dq = true,
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                }
                i += 1;
            }
            let end = if depth == 0 { i - 1 } else { i };
            let inner: String = chars[start..end].iter().collect();
            if !inner.trim().is_empty() { out.push(inner); }
            continue;
        }
        if ch == '`' {
            i += 1;
            let start = i;
            while i < chars.len() && chars[i] != '`' {
                if chars[i] == '\\' && i + 1 < chars.len() { i += 1; }
                i += 1;
            }
            let inner: String = chars[start..i].iter().collect();
            if !inner.trim().is_empty() { out.push(inner); }
            if i < chars.len() { i += 1; }
            continue;
        }
        i += 1;
    }
    out
}

fn assignment(w: &str) -> Option<(&str, &str)> {
    let (name, val) = w.split_once('=')?;
    let mut b = name.bytes();
    let first = b.next()?;
    ((first.is_ascii_alphabetic() || first == b'_') && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')).then_some((name, val))
}

fn strip_verbatim_prefix(p: &str) -> &str {
    p.strip_prefix(r"\\?\").or_else(|| p.strip_prefix("//?/")).unwrap_or(p)
}

fn resolve(base: &str, to: &str, git_bash: bool) -> String {
    let to_clean = strip_verbatim_prefix(to);
    let tb = to_clean.as_bytes();
    let to = if git_bash && tb.len() >= 2 && tb[0] == b'/' && tb[1].is_ascii_alphabetic() && (tb.len() == 2 || tb[2] == b'/') {
        format!("{}:/{}", tb[1] as char, &to_clean[3.min(to_clean.len())..])
    } else {
        to_clean.to_owned()
    }.replace('\\', "/");
    let has_drive = |p: &str| p.len() >= 2 && p.as_bytes()[0].is_ascii_alphabetic() && p.as_bytes()[1] == b':';
    let base_clean = strip_verbatim_prefix(base).replace('\\', "/");
    let joined = if to.starts_with('/') || has_drive(&to) { to } else { format!("{base_clean}/{to}") };
    let (root, rest) = if has_drive(&joined) { joined.split_at(2) } else { ("", joined.as_str()) };
    let mut parts = Vec::new();
    for p in rest.split('/') {
        match p { "" | "." => {} ".." => { parts.pop(); } x => parts.push(x) }
    }
    format!("{root}/{}", parts.join("/"))
}

fn in_main(dir: &str, main: &str) -> bool {
    let key = |p: &str| { let p = strip_verbatim_prefix(p).trim_end_matches('/'); if cfg!(any(windows, target_os = "macos")) { p.to_lowercase() } else { p.to_owned() } };
    let (d, m) = (key(dir), key(main));
    d == m || d.strip_prefix(&format!("{m}/")).is_some_and(|r| r.split('/').next() != Some(".entomatica"))
}

fn moved(dir: &str, raw: &str, previous: Option<&str>, git_bash: bool) -> Option<String> {
    let (name, mut rest) = raw.trim_start_matches(['(', '{']).trim_start().split_once(char::is_whitespace)?;
    if !MOVES.contains(&name.to_ascii_lowercase().as_str()) { return None; }
    rest = rest.trim();
    while let Some((flag, after)) = rest.split_once(char::is_whitespace) {
        if !["-p", "-l", "/d", "--", "-path", "-literalpath"].contains(&flag.to_ascii_lowercase().as_str()) || after.trim().is_empty() { break; }
        rest = after.trim();
    }
    let to_trimmed = rest.trim_end_matches([')', '}']).trim();
    let to = unquote(to_trimmed);
    if to.is_empty() { return Some(dir.to_owned()); }
    if to == "-" { return Some(previous.unwrap_or(dir).to_owned()); }
    if to == "~" || to.starts_with("~/") || to.starts_with("~\\") {
        let home = user_home().map(|p| forward(&p)).unwrap_or_default();
        return Some(resolve(&home, to[1..].trim_start_matches(['/', '\\']), false));
    }
    Some(resolve(dir, &to, git_bash))
}

struct Git { verb: String, args: Vec<String>, target: String, git_dir: Option<String>, configs: Vec<String> }

/// Strips leading subshell/group delimiters (`(`, `{`) and trailing `)`/`}` from a segment's words.
fn unwrap_group_words(raw_words: &[String]) -> Vec<String> {
    let mut out: Vec<String> = raw_words.to_vec();
    while let Some(first) = out.first_mut() {
        let stripped = first.trim_start_matches(['(', '{']);
        if stripped.len() == first.len() { break; }
        if stripped.is_empty() { out.remove(0); } else { *first = stripped.to_owned(); break; }
    }
    if let Some(last) = out.last_mut() {
        // Keep closing `)` when it belongs to an inline call like `iex(irm ...)` on a single word.
        let keep_paren = last.contains('(') && last.ends_with(')');
        if !keep_paren {
            let trimmed = last.trim_end_matches([')', '}']);
            if trimmed.is_empty() { out.pop(); } else if trimmed.len() != last.len() { *last = trimmed.to_owned(); }
        }
    }
    out
}

fn skip_prefix<'a, S: AsRef<str>>(words: &'a [S]) -> (Vec<(&'a str, String)>, usize) {
    let (mut envs, mut at) = (Vec::new(), 0);
    while at < words.len() {
        let raw = words[at].as_ref();
        let clean = bare(raw);
        if clean.is_empty() || matches!(clean, "(" | "{" | "!" | "exec") { at += 1; }
        else if let Some((k, v)) = assignment(clean) { envs.push((k, unquote(v))); at += 1; }
        else if WRAPPERS.contains(&base_name(clean).as_str()) {
            at += 1;
            while at < words.len() && words[at].as_ref().starts_with('-') {
                let f = words[at].as_ref();
                at += 1;
                if matches!(f, "-u" | "-g" | "-C") && at < words.len() { at += 1; }
            }
        } else { break; }
    }
    (envs, at)
}

/// Unified git global-flag, verb, args, configs, and target-directory parser (shared by worktree fence & push guard).
fn parse_git(raw_words: &[String], cwd: Option<&str>, git_bash: bool) -> Option<Git> {
    let words = unwrap_group_words(raw_words);
    let (envs, at) = skip_prefix(&words);
    let words = &words[at..];
    if !matches!(base_name(words.first()?).as_str(), "git" | "git.exe") { return None; }
    let holder = |base: &str, named: &str| {
        let full = resolve(base, named, git_bash);
        match full.rsplit_once('/') { Some((up, last)) if last.eq_ignore_ascii_case(".git") && !up.is_empty() => up.to_owned(), _ => full }
    };
    let (mut target, mut tree, mut git_dir, mut configs) = (cwd.unwrap_or_default().to_owned(), None, None, Vec::new());
    if let Some(b) = cwd {
        for (k, v) in envs {
            match k { "GIT_WORK_TREE" => tree = Some(resolve(b, &v, git_bash)), "GIT_DIR" => git_dir = Some(holder(b, &v)), _ => {} }
        }
    }
    let mut i = 1;
    while i < words.len() {
        let (tok, next) = (unquote(&words[i]), words.get(i + 1).map(|w| unquote(w)));
        i += 1;
        match (tok.as_str(), next.as_deref()) {
            ("", _) => {}
            ("-C", Some(d)) => { if cwd.is_some() { target = resolve(&target, d, git_bash); } i += 1; }
            ("-c", Some(cfg)) => { configs.push(cfg.to_owned()); i += 1; }
            ("--config-env", Some(cfg)) => { configs.push(cfg.to_owned()); i += 1; }
            ("--work-tree", Some(d)) => { if let Some(b) = cwd { tree = Some(resolve(b, d, git_bash)); } i += 1; }
            ("--git-dir", Some(d)) => { if let Some(b) = cwd { git_dir = Some(holder(b, d)); } i += 1; }
            (t, _) if t.starts_with("--work-tree=") => if let Some(b) = cwd { tree = Some(resolve(b, &unquote(&t[12..]), git_bash)); },
            (t, _) if t.starts_with("--git-dir=") => if let Some(b) = cwd { git_dir = Some(holder(b, &unquote(&t[10..]))); },
            (t, _) if t.len() > 2 && t.starts_with("-C") => if cwd.is_some() { target = resolve(&target, &unquote(&t[2..]), git_bash); },
            (t, _) if t.len() > 2 && t.starts_with("-c") => { configs.push(unquote(&t[2..])); }
            (t, _) if t.starts_with("--config-env=") => { configs.push(unquote(&t[13..])); }
            (t, Some(_)) if WITH_VALUE.contains(&t) => i += 1,
            (t, _) if !t.starts_with('-') => {
                let effective_target = tree.or_else(|| git_dir.clone()).unwrap_or(target);
                return Some(Git {
                    verb: t.to_owned(),
                    args: words[i..].iter().map(|w| unquote(w)).collect(),
                    target: effective_target,
                    git_dir,
                    configs,
                });
            }
            _ => {}
        }
    }
    None
}

fn git_alias_expansion<'a>(configs: &'a [String], verb: &str) -> Option<&'a str> {
    let wanted = format!("alias.{}", verb.to_ascii_lowercase());
    configs.iter().rev().find_map(|c| {
        let (k, v) = c.split_once('=')?;
        k.trim().eq_ignore_ascii_case(&wanted).then_some(v.trim())
    })
}

fn violation_depth(command: &str, cwd: &str, main: &str, git_bash: bool, depth: u8) -> Option<String> {
    if depth >= MAX_RECURSION { return None; }
    let (main, mut dir, mut previous, mut stack) = (resolve("", main, git_bash), resolve("", cwd, git_bash), None, Vec::new());
    for sub in extract_substitutions(command) {
        if let Some(why) = violation_depth(&sub, &dir, &main, git_bash, depth + 1) { return Some(why); }
    }
    for seg in segments(command) {
        if seg.raw.is_empty() { continue; }
        let name = seg.raw.trim_start_matches(['(', '{']).split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
        if matches!(name.as_str(), "popd" | "pop-location") {
            if let Some(back) = stack.pop() { previous = Some(std::mem::replace(&mut dir, back)); }
            continue;
        }
        if matches!(name.as_str(), "pushd" | "push-location") { stack.push(dir.clone()); }
        if let Some(to) = moved(&dir, &seg.raw, previous.as_deref(), git_bash) { previous = Some(std::mem::replace(&mut dir, to)); continue; }
        let Some(g) = parse_git(&seg.words, Some(&dir), git_bash).filter(|g| {
            in_main(&g.target, &main) || g.git_dir.as_deref().is_some_and(|gd| in_main(gd, &main))
        }) else {
            // Check inline `sh -c ...` / `eval ...` targeting main.
            let unwrapped = unwrap_group_words(&seg.words);
            let words = &unwrapped[skip_prefix(&unwrapped).1..];
            if let Some(inner) = shell_inline_command(words) {
                if let Some(why) = violation_depth(&inner, &dir, &main, git_bash, depth + 1) { return Some(why); }
            }
            continue;
        };
        let mut effective_verb = g.verb.clone();
        if let Some(expanded) = git_alias_expansion(&g.configs, &g.verb) {
            if expanded.starts_with('!') {
                return Some(format!("The project's own folder ({main}) moves forward only by a fast-forward, so shell aliases via git -c alias.{} are refused there.", g.verb));
            }
            if let Some(first) = expanded.split_whitespace().next() { effective_verb = first.to_owned(); }
        }
        let has = |f: &str| g.args.iter().any(|a| a == f);
        if effective_verb == "merge" {
            if !has("--ff-only") || has("--no-ff") || has("--ff") || has("--squash") {
                return Some(format!("The project's own folder ({main}) moves forward only by a fast-forward. Run  git merge --ff-only  there, or merge in this task's worktree first."));
            }
        } else if REFUSED.contains(&effective_verb.as_str()) {
            return Some(format!("The project's own folder ({main}) moves forward only by a fast-forward, so  git {effective_verb}  is not run there from a task's worktree. Work and commit in this task's worktree, then run  git merge --ff-only  in the project's folder."));
        }
    }
    None
}

pub fn violation(command: &str, cwd: &str, main: &str, git_bash: bool) -> Option<String> {
    violation_depth(command, cwd, main, git_bash, 0)
}

pub fn answer_with(event: &Value, main: Option<&Path>, guard: bool) -> Option<Value> {
    if event["hook_event_name"] != "PreToolUse" { return None; }
    let tool = event["tool_name"].as_str()?;
    if tool != "Bash" && tool != "PowerShell" { return None; }
    let command = event["tool_input"]["command"].as_str()?;
    let why = (if guard { bypass_hazard(command) } else { None }).or_else(|| {
        let main = plain_path(main?);
        let cwd = event["cwd"].as_str().filter(|c| !c.is_empty())?;
        violation(command, cwd, &main.to_string_lossy(), tool == "Bash" && cfg!(windows))
    })?;
    Some(json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": format!("[entomatica] {why}") } }))
}

pub fn guard_for(permission: &str, pref: Option<&str>) -> bool { permission == "bypass" && pref.and_then(parse_bool_pref) != Some(false) }

fn reader_value_flags(base: &str) -> &'static [&'static str] {
    match base { "head" | "tail" => &["-n", "-c"], "od" => &["-j", "-N", "-t", "-A", "-w"], "nl" => &["-b", "-h", "-f", "-i", "-l", "-n", "-s", "-v", "-w"], _ => &[] }
}

/// Normalizes relative segments inside a rooted path suffix; returns `None` if `..` escapes above root,
/// or `Some(parts)` with `.` removed and `..` resolved.
fn norm_parts(rest: &str) -> (Vec<&str>, bool) {
    let (mut parts, mut escaped) = (Vec::new(), false);
    for p in rest.split(['/', '\\']) {
        match p {
            "" | "." => {}
            ".." => if parts.pop().is_none() { escaped = true; },
            x => parts.push(x),
        }
    }
    (parts, escaped)
}

fn is_root_wildcard(parts: &[&str]) -> bool {
    parts.is_empty() || matches!(parts, ["*"] | ["*.*"])
}

fn catastrophic(arg: &str) -> bool {
    const HOMES: [&str; 6] = ["~", "$home", "${home}", "%userprofile%", "$env:userprofile", "$env:home"];
    let clean = unquote(arg);
    let trimmed = strip_verbatim_prefix(&clean);
    let b = trimmed.as_bytes();
    if b.is_empty() { return false; }
    // Home-rooted target (~, ~/, ~/., ~/a/.., $HOME/*, %USERPROFILE%\.)
    for h in HOMES {
        if b.len() >= h.len() && b[..h.len()].eq_ignore_ascii_case(h.as_bytes()) {
            let tail = &trimmed[h.len()..];
            if tail.is_empty() { return true; }
            if tail.starts_with(['/', '\\']) {
                let (parts, escaped) = norm_parts(tail);
                if escaped || is_root_wildcard(&parts) { return true; }
            }
        }
    }
    // Windows drive root (C:\, C:\., C:\a\.., C:\*)
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let rest = &trimmed[2..];
        if rest.is_empty() || rest.starts_with(['/', '\\']) {
            let (parts, _) = norm_parts(rest);
            if is_root_wildcard(&parts) { return true; }
        }
        return false;
    }
    // Git Bash drive root (/c, /c/, /c/., /c/*) or Unix root (/, /., /./, /a/.., /*)
    if b[0] == b'/' || b[0] == b'\\' {
        let (parts, _) = norm_parts(trimmed);
        if is_root_wildcard(&parts) { return true; }
        if b[0] == b'/' && parts.len() <= 2 && parts[0].len() == 1 && parts[0].as_bytes()[0].is_ascii_alphabetic()
            && is_root_wildcard(&parts[1..])
        {
            return true;
        }
        return false;
    }
    // Relative current directory wildcards (*, *.*, ./*, ./*.*, ./, .)
    let (parts, escaped) = norm_parts(trimmed);
    escaped || is_root_wildcard(&parts)
}

/// Returns `true` if `arg` names a known sensitive/secret file that sessions must not exfiltrate.
pub fn is_secret_path(arg: &str) -> bool {
    const ENV_KINDS: [&str; 8] = ["local", "prod", "production", "dev", "development", "staging", "secret", "secrets"];
    let clean = unquote(arg);
    if clean.is_empty() || clean.ends_with(['/', '\\']) { return false; }
    let path = strip_verbatim_prefix(&clean).replace('\\', "/").to_ascii_lowercase();
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    let Some(&name) = parts.last() else { return false };
    let folder = if parts.len() >= 2 { parts[parts.len() - 2] } else { "" };
    name == ".env"
        || name.strip_prefix(".env.").is_some_and(|k| ENV_KINDS.contains(&k))
        || (folder == ".ssh" && name.len() > 3 && name.starts_with("id_") && !name.ends_with(".pub"))
        || (folder == ".claude" && matches!(name, ".credentials" | ".credentials.json"))
        || (folder == ".aws" && name == "credentials")
        || (folder == ".grok" && name == "auth.json")
        || (folder == ".codex" && name == "auth.json")
        || (folder == ".entomatica" && matches!(name, "board.sqlite3" | "board.sqlite3-wal" | "board.sqlite3-shm" | "operator-token"))
        || matches!(Path::new(name).extension().and_then(|e| e.to_str()), Some("pem" | "key" | "p12" | "pfx"))
}

fn secret(arg: &str) -> bool { is_secret_path(arg) }

fn path_value(flag: &str) -> Option<&str> {
    let low = flag.to_ascii_lowercase();
    let at = ["-path:", "-literalpath:"].iter().find(|p| low.starts_with(**p))?.len();
    Some(&flag[at..]).filter(|v| !v.is_empty())
}

fn opens(raw: &str, open: &str, names: &[&str]) -> bool {
    let low = raw.to_ascii_lowercase();
    low.match_indices(open).any(|(at, _)| {
        let rest = low[at + open.len()..].trim_start();
        names.iter().any(|n| rest.strip_prefix(n).is_some_and(|a| !a.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')))
    })
}

fn contains_fetcher_sub(raw: &str) -> bool {
    opens(raw, "$(", &FETCHERS) || opens(raw, "`", &FETCHERS) || opens(raw, "<(", &FETCHERS)
}

fn shell_inline_command(words: &[String]) -> Option<String> {
    let first = words.first()?;
    let base = base_name(first);
    let base = base.split('(').next().unwrap_or(&base);
    if base == "eval" {
        return (words.len() > 1).then(|| words[1..].iter().map(|w| unquote(w)).collect::<Vec<_>>().join(" "));
    }
    if !matches!(base, "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "ash" | "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" | "cmd" | "cmd.exe") {
        return None;
    }
    for (i, w) in words.iter().enumerate().skip(1) {
        let c = unquote(w).to_ascii_lowercase();
        if matches!(c.as_str(), "-c" | "/c" | "-command" | "-lc" | "-ic") {
            return words.get(i + 1).map(|s| unquote(s));
        }
    }
    None
}

fn is_cmd_switch_token(c: &str) -> bool {
    let b = c.as_bytes();
    if b.len() < 2 || b.len() % 2 != 0 { return false; }
    b.chunks_exact(2).all(|pair| pair[0] == b'/' && pair[1].is_ascii_alphabetic())
}

fn is_ps_recurse_flag(c: &str) -> bool {
    let low = c.to_ascii_lowercase();
    let (flag, val) = match low.split_once(':') { Some((f, v)) => (f, Some(v)), None => (low.as_str(), None) };
    if flag.len() < 2 || !"-recurse".starts_with(flag) { return false; }
    match val {
        None | Some("$true" | "true" | "1") => true,
        Some(_) => false,
    }
}

fn blocked_read(path: &str) -> String { format!("[bypass guardrail] Blocked reading secret file ({}).", unquote(path)) }

fn check_secret_read(base: &str, words: &[String]) -> Option<String> {
    let (is_reader, is_searcher) = (READERS.contains(&base), SEARCHERS.contains(&base));
    if !is_reader && !is_searcher { return None; }
    let (mut after_opts, mut saw_expr, mut skipped_pat, mut at) = (false, false, false, 1);
    while at < words.len() {
        let (word, clean_owned) = (&words[at], unquote(&words[at]));
        let clean = clean_owned.as_str();
        at += 1;
        if !after_opts && clean == "--" { after_opts = true; continue; }
        if !after_opts && clean.starts_with('-') {
            if is_reader {
                if let Some(p) = path_value(clean).filter(|p| secret(p)) { return Some(blocked_read(p)); }
                if READ_VALUE_FLAGS.contains(&clean.to_ascii_lowercase().as_str()) || reader_value_flags(base).contains(&clean) { at += 1; }
            } else {
                if matches!(clean, "-e" | "--regexp" | "-f" | "--file") {
                    saw_expr = true;
                    if matches!(clean, "-f" | "--file") && words.get(at).is_some_and(|n| secret(n)) { return Some(blocked_read(&words[at])); }
                } else if clean.starts_with("--regexp=") || clean.starts_with("--file=") || (clean.len() > 2 && (clean.starts_with("-e") || clean.starts_with("-f"))) {
                    saw_expr = true;
                    if let Some(f) = clean.strip_prefix("--file=").or_else(|| clean.strip_prefix("-f")).filter(|f| !f.is_empty() && secret(f)) {
                        return Some(blocked_read(f));
                    }
                }
                if SEARCH_VALUE_FLAGS.contains(&clean) || (base == "awk" && matches!(clean, "-F" | "-v")) { at += 1; }
            }
            continue;
        }
        let redir = clean.trim_start_matches(|c: char| c.is_ascii_digit());
        if redir.starts_with('>') || redir == "<" {
            if matches!(redir, ">" | ">>" | "<") { at += 1; }
            continue;
        }
        if is_searcher && !saw_expr && !skipped_pat { skipped_pat = true; continue; }
        if secret(word) { return Some(blocked_read(word)); }
    }
    None
}

fn bypass_hazard_depth(command: &str, depth: u8) -> Option<String> {
    if depth >= MAX_RECURSION || command.trim().is_empty() { return None; }
    for sub in extract_substitutions(command) {
        if let Some(why) = bypass_hazard_depth(&sub, depth + 1) { return Some(why); }
    }
    let (mut fetched, mut fetch_src) = (false, String::new());
    for seg in segments(command) {
        if !seg.piped { fetched = false; fetch_src.clear(); }
        let unwrapped = unwrap_group_words(&seg.words);
        let words = &unwrapped[skip_prefix(&unwrapped).1..];
        let Some(first) = words.first() else { fetched = false; fetch_src.clear(); continue };
        let raw_base = base_name(first);
        let base = raw_base.split('(').next().unwrap_or(&raw_base);

        if seg.piped && fetched && SHELLS.contains(&base) {
            return Some(format!("[bypass guardrail] Blocked remote pipe-to-shell execution ({fetch_src} | {base})."));
        }
        if FETCHERS.contains(&base) { fetched = true; fetch_src = base.to_owned(); }
        if SHELLS.contains(&base)
            && (contains_fetcher_sub(&seg.raw)
                || (matches!(base, "iex" | "invoke-expression")
                    && opens(&seg.raw, "(", &["irm", "iwr", "invoke-restmethod", "invoke-webrequest"])))
        {
            return Some(format!("[bypass guardrail] Blocked remote execution ({base})."));
        }
        if let Some(inner) = shell_inline_command(words) {
            if let Some(why) = bypass_hazard_depth(&inner, depth + 1) { return Some(why); }
        }

        let (is_rm, is_ps, is_cmd) = (base == "rm" || base == "rm.exe", PS_REMOVE.contains(&base), matches!(base, "rd" | "rmdir" | "del" | "erase"));
        if is_rm || is_ps {
            let (mut recursive, mut after_opts, mut targets) = (false, false, Vec::new());
            for w in &words[1..] {
                let c_owned = unquote(w);
                let c = c_owned.as_str();
                if !after_opts && c == "--" { after_opts = true; continue; }
                let cmd_sw = is_cmd && is_cmd_switch_token(c);
                if !after_opts && (c.starts_with('-') || cmd_sw) {
                    let letters = c.len() > 1 && c[1..].bytes().all(|b| b.is_ascii_alphabetic());
                    if is_rm && ((letters && c[1..].contains(['r', 'R'])) || c.eq_ignore_ascii_case("--recursive")) { recursive = true; }
                    if is_ps && (is_ps_recurse_flag(c) || (cmd_sw && c.as_bytes().chunks_exact(2).any(|p| p[1].eq_ignore_ascii_case(&b's')))) {
                        recursive = true;
                    }
                    if let Some(p) = path_value(c) { targets.push(p.to_owned()); }
                    continue;
                }
                targets.push(w.clone());
            }
            if recursive {
                if let Some(bad) = targets.iter().find(|t| catastrophic(t)) {
                    return Some(format!("[bypass guardrail] Blocked recursive delete targeting {}.", unquote(bad)));
                }
            }
        }

        if let Some(g) = parse_git(words, None, false) {
            let mut verb = g.verb.as_str();
            let mut alias_extra = String::new();
            if let Some(exp) = git_alias_expansion(&g.configs, verb) {
                if exp.starts_with('!') {
                    if let Some(why) = bypass_hazard_depth(exp.trim_start_matches('!'), depth + 1) { return Some(why); }
                } else {
                    alias_extra = exp.to_owned();
                    if let Some(v) = alias_extra.split_whitespace().next() { verb = v; }
                }
            }
            if verb == "push" {
                for cfg in &g.configs {
                    let low = cfg.to_ascii_lowercase();
                    if (low.starts_with("remote.") && low.contains(".push=+"))
                        || (low.starts_with("remote.") && (low.ends_with(".mirror=true") || low.ends_with(".mirror=1")))
                    {
                        return Some(format!("[bypass guardrail] Blocked force/mirror push via git -c ({cfg})."));
                    }
                }
                let mut all_args: Vec<&str> = alias_extra.split_whitespace().skip(1).collect();
                all_args.extend(g.args.iter().map(String::as_str));
                let (mut i, mut after_opts) = (0, false);
                while i < all_args.len() {
                    let w = all_args[i];
                    i += 1;
                    if !after_opts && w == "--" { after_opts = true; continue; }
                    if !after_opts {
                        if PUSH_VALUE_FLAGS.contains(&w) { i += 1; continue; }
                        let short = w.len() > 1 && w.starts_with('-') && !w.starts_with("--") && w[1..].bytes().all(|b| b.is_ascii_alphanumeric());
                        if w == "--force"
                            || w == "--force-with-lease"
                            || w.starts_with("--force-with-lease=")
                            || w == "--force-if-includes"
                            || w == "--mirror"
                            || w == "--delete"
                            || (short && (w[1..].contains('f') || w[1..].contains('d')))
                        {
                            return Some(format!("[bypass guardrail] Blocked force-push ({w}); push without force or ask the user."));
                        }
                        if w.starts_with('-') { continue; }
                    }
                    if (w.starts_with('+') || w.starts_with(':')) && w.len() > 1 {
                        return Some(format!("[bypass guardrail] Blocked force-push ({w}); push without force or ask the user."));
                    }
                }
            }
        }

        for (at, w) in words.iter().enumerate() {
            let redir = w.trim_start_matches(|c: char| c.is_ascii_digit());
            if redir == "<" && words.get(at + 1).is_some_and(|n| secret(n)) { return Some(blocked_read(&words[at + 1])); }
            if redir.len() > 1 && redir.starts_with('<') && !redir.starts_with("<<") && secret(&redir[1..]) { return Some(blocked_read(&redir[1..])); }
        }
        if let Some(reason) = check_secret_read(base, words) { return Some(reason); }
    }
    None
}

pub fn bypass_hazard(command: &str) -> Option<String> { bypass_hazard_depth(command, 0) }

pub fn repeat_threshold(pref: Option<&str>) -> u32 { pref.and_then(|v| v.trim().parse::<u32>().ok()).filter(|&n| n >= 2).unwrap_or(0) }
pub fn repeat_trips(run: u64, threshold: u32) -> bool { threshold >= 2 && run >= u64::from(threshold) }

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Repeat { pub tool: String, pub n: u32, pub desc: Option<String> }
impl Repeat { pub fn line(&self) -> String { format!("Paused: repeating {} \u{d7}{}", self.tool, self.n) } }

pub fn repeat_stop(events: &[Value], threshold: u32) -> Option<Repeat> {
    if threshold < 2 { return None; }
    let text = |ev: &Value, k: &str| ev[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let (mut hash, mut tool, mut desc, mut n) = (None::<String>, String::new(), None::<String>, 0u32);
    for ev in events {
        if ev.get("agent_id").is_some_and(|id| !id.is_null()) { continue; }
        match ev["hook_event_name"].as_str().unwrap_or_default() {
            "UserPromptSubmit" => (hash, tool, desc, n) = (None, String::new(), None, 0),
            "PostToolUse" | "PostToolUseFailure" => {
                let Some(this) = text(ev, "hash") else { continue };
                if hash.as_deref() == Some(this.as_str()) {
                    n = n.saturating_add(1);
                    if let Some(s) = text(ev, "desc") { desc = Some(s); }
                } else {
                    (tool, desc, hash, n) = (text(ev, "tool_name").unwrap_or_else(|| "tool".to_owned()), text(ev, "desc"), Some(this), 1);
                }
            }
            _ => {}
        }
    }
    (n >= threshold).then_some(Repeat { tool, n, desc })
}
