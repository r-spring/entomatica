//! A session in a task's own worktree may move the project's own folder forward only by a
//! fast-forward merge. Before such a session runs a shell command, its provider asks here, and
//! a git command that would change the project's folder any other way is refused, with the
//! reason. Reading there (`status`, `log`, `diff`) and `git merge --ff-only` are let through.
//!
//! Adapted from `mainCheckoutViolation`, `parseGitInvocation`, `splitBypassSegments`,
//! `unwrapPrefix`, `moved`, `resolvePath` and `isMainCheckoutPath` in
//! `hook/agent-fence.js`, in r-spring/entomatical `development/entomatica`
//! at 1a7e7f0 (GNU GPL version 3, by its LICENSE file). What is kept: which git verbs are
//! refused, that a merge must be `--ff-only`, how a command line is split outside its quotes,
//! and how `cd`, `pushd`, `-C`, `--work-tree`, `--git-dir`, `GIT_WORK_TREE`, `GIT_DIR` and Git
//! Bash's drive paths are followed to the folder a command works on. What differs: paths are
//! worked out without a pattern library; the guard is given to a task that has its own worktree,
//! where the original looked at the folder a command ran from; and the original fence's other
//! rules (`npm ci` on linked packages, the bypass guardrail, the `ab-` sub-agents) are not here.
//!
//! It reads the words of a command and nothing else. A command inside a script, inside
//! `bash -c "..."` or behind an alias is not seen, as in the original.
//!
//! Two guards of F185 are here as well. The Safe Bypass guardrail refuses four kinds of shell
//! command in a session that runs in Bypass: a recursive delete of a root, a drive, a home folder
//! or a bare wildcard; a force-push; a download piped into a shell; and a shell read of a secrets
//! file. Adapted from `bypassHazard`, `isCatastrophicDeleteTarget`, `isSecretReadPath`, `gitVerb`
//! and `unwrapPrefix` in `hook/agent-fence.js` at the same revision and
//! licence. What is kept: the four kinds, the program and flag lists, and the reasons' words.
//! What differs: the patterns are matched on bytes without a pattern library; a quoted value is
//! already one word here, so `gitVerb`'s search for a closing quote is not needed; and the guard
//! is on when the session's environment says so (`ENTOMATICA_BYPASS_GUARD=1`), or when a caller
//! asks for it with `answer_with`.
//!
//! The repeating-call circuit breaker is `repeatStopCheck` from
//! `src/loop-breaker.ts` at the same revision and licence, kept as it was
//! over the same event fields, with `repeat_trips` for a count the board already keeps. It is off
//! unless the user sets a threshold, and it only says that a session should be paused: the caller
//! stops the session the way `stop ID` does.
use serde_json::{json, Value};
use std::env;
use std::path::Path;

const REFUSED: [&str; 16] = [
    "commit", "stash", "reset", "checkout", "switch", "restore", "clean", "rebase", "cherry-pick", "revert", "add", "rm",
    "mv", "pull", "apply", "am",
];
const WITH_VALUE: [&str; 7] = ["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env", "--super-prefix"];
const WRAPPERS: [&str; 7] = ["env", "command", "sudo", "nohup", "time", "nice", "&"];
const MOVES: [&str; 6] = ["cd", "pushd", "sl", "chdir", "set-location", "push-location"];

struct Segment {
    words: Vec<String>,
    raw: String,
    /// The segment reads what the one before it wrote, through a `|`.
    piped: bool,
}

#[derive(Default)]
struct Split {
    out: Vec<Segment>,
    words: Vec<String>,
    word: String,
    raw: String,
    piped: bool,
}

impl Split {
    fn end_word(&mut self) {
        if !self.word.is_empty() {
            self.words.push(std::mem::take(&mut self.word));
        }
    }

    // Ends the segment. `pipe` says the next one reads this one's output.
    fn end_segment(&mut self, pipe: bool) {
        self.end_word();
        let (words, raw) = (std::mem::take(&mut self.words), std::mem::take(&mut self.raw));
        let piped = std::mem::replace(&mut self.piped, pipe);
        if !words.is_empty() || !raw.trim().is_empty() {
            self.out.push(Segment { words, raw: raw.trim().to_owned(), piped });
        }
    }
}

// A command line as the commands it runs one after another: split outside quotes at `;`, `&&`,
// `||`, `|` and new lines, each with its words.
fn segments(command: &str) -> Vec<Segment> {
    let chars: Vec<char> = command.chars().collect();
    let mut split = Split::default();
    let mut quote: Option<char> = None;
    let mut at = 0;
    while at < chars.len() {
        let (ch, next) = (chars[at], chars.get(at + 1).copied().unwrap_or('\0'));
        at += 1;
        if let Some(open) = quote {
            split.word.push(ch);
            split.raw.push(ch);
            if ch == open {
                quote = None;
            } else if open == '"' && ch == '\\' && (next == '"' || next == '\\') {
                // `"C:\folder\"` ends a Windows path: there the backslash escapes nothing.
                let after = chars.get(at + 1).copied();
                let ends_path = next == '"' && after.is_none_or(|c| c.is_whitespace() || ";|&)".contains(c));
                if !ends_path {
                    split.word.push(next);
                    split.raw.push(next);
                    at += 1;
                }
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                split.word.push(ch);
                split.raw.push(ch);
            }
            '\r' if next == '\n' => {
                split.end_segment(false);
                at += 1;
            }
            ';' | '\n' => split.end_segment(false),
            '&' if next == '&' => {
                split.end_segment(false);
                at += 1;
            }
            '|' if next == '|' => {
                split.end_segment(false);
                at += 1;
            }
            '|' => split.end_segment(true),
            ' ' | '\t' => {
                split.end_word();
                split.raw.push(ch);
            }
            _ => {
                split.word.push(ch);
                split.raw.push(ch);
            }
        }
    }
    split.end_segment(false);
    split.out
}

fn bare(word: &str) -> &str {
    word.trim_matches(['"', '\'']).trim()
}

fn base_name(word: &str) -> String {
    bare(word).rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase()
}

// `NAME=value`, as a shell sets a variable for one command.
fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let mut letters = name.bytes();
    let first = letters.next()?;
    ((first.is_ascii_alphabetic() || first == b'_') && letters.all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .then_some((name, value))
}

// `/c/Users`, as Git Bash writes a drive.
fn drive_path(path: &str, git_bash: bool) -> String {
    let b = path.as_bytes();
    if git_bash && b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/') {
        return format!("{}:/{}", b[1] as char, &path[3.min(path.len())..]);
    }
    path.to_owned()
}

// A full path with its `.` and `..` worked out, in forward slashes. Nothing is read from disk.
fn resolve(base: &str, to: &str, git_bash: bool) -> String {
    let to = drive_path(to, git_bash).replace('\\', "/");
    let drive = |path: &str| {
        let b = path.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    };
    let joined = if to.starts_with('/') || drive(&to) {
        to
    } else {
        format!("{}/{to}", base.replace('\\', "/"))
    };
    let (root, rest) = if drive(&joined) { joined.split_at(2) } else { ("", joined.as_str()) };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("{root}/{}", parts.join("/"))
}

fn key(path: &str) -> String {
    let path = path.trim_end_matches('/');
    if cfg!(any(windows, target_os = "macos")) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

// Is this the project's own folder, or a folder in it that is not the board's?
fn in_main(dir: &str, main: &str) -> bool {
    let (dir, main) = (key(dir), key(main));
    if dir == main {
        return true;
    }
    match dir.strip_prefix(&format!("{main}/")) {
        Some(rest) => rest.split('/').next() != Some(".entomatica"),
        None => false,
    }
}

// The name a segment starts with, as a shell reads it.
fn first_name(raw: &str) -> String {
    raw.trim_start_matches('(')
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

// Where `cd`, `pushd` or `Set-Location` leaves the shell, or None when the segment is none of them.
fn moved(dir: &str, raw: &str, previous: Option<&str>, git_bash: bool) -> Option<String> {
    let text = raw.trim_start_matches('(').trim_start();
    let (name, rest) = text.split_once(char::is_whitespace)?;
    if !MOVES.contains(&name.to_ascii_lowercase().as_str()) {
        return None;
    }
    let mut rest = rest.trim();
    while let Some((flag, after)) = rest.split_once(char::is_whitespace) {
        let flag = flag.to_ascii_lowercase();
        if !["-p", "-l", "/d", "--", "-path", "-literalpath"].contains(&flag.as_str()) || after.trim().is_empty() {
            break;
        }
        rest = after.trim();
    }
    let mut to = rest.trim_end_matches(')').trim();
    for quote in ['"', '\''] {
        if to.len() >= 2 && to.starts_with(quote) && to.ends_with(quote) {
            to = &to[1..to.len() - 1];
        }
    }
    if to.is_empty() {
        return Some(dir.to_owned());
    }
    if to == "-" {
        return Some(previous.unwrap_or(dir).to_owned());
    }
    if to == "~" || to.starts_with("~/") || to.starts_with("~\\") {
        let home = env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default();
        return Some(resolve(&home, to[1..].trim_start_matches(['/', '\\']), false));
    }
    Some(resolve(dir, to, git_bash))
}

struct Git {
    verb: String,
    args: Vec<String>,
    target: String,
}

// Skips leading assignments and wrapper programs, returning the env pairs seen and where the
// real command starts.
fn skip_prefix<'a, S: AsRef<str>>(words: &'a [S]) -> (Vec<(&'a str, &'a str)>, usize) {
    let mut envs = Vec::new();
    let mut at = 0;
    while at < words.len() {
        let clean = bare(words[at].as_ref());
        if clean.is_empty() {
            at += 1;
        } else if let Some((name, value)) = assignment(clean) {
            envs.push((name, bare(value)));
            at += 1;
        } else if WRAPPERS.contains(&base_name(clean).as_str()) {
            at += 1;
            while at < words.len() && words[at].as_ref().starts_with('-') {
                let flag = words[at].as_ref();
                at += 1;
                if matches!(flag, "-u" | "-g" | "-C") && at < words.len() {
                    at += 1;
                }
            }
        } else {
            break;
        }
    }
    (envs, at)
}

// A git command's verb, its arguments, and the folder it works on.
fn git(words: &[String], cwd: &str, git_bash: bool) -> Option<Git> {
    let mut words: Vec<&str> = words.iter().map(String::as_str).collect();
    if let Some(first) = words.first_mut() {
        *first = first.trim_start_matches('(');
    }
    words.retain(|word| !word.is_empty());
    let (envs, at) = skip_prefix(&words);
    let (mut env_tree, mut env_dir) = (None, None);
    for (name, value) in envs {
        match name {
            "GIT_WORK_TREE" => env_tree = Some(value.to_owned()),
            "GIT_DIR" => env_dir = Some(value.to_owned()),
            _ => {}
        }
    }
    let words = &words[at..];
    if !matches!(base_name(words.first()?).as_str(), "git" | "git.exe") {
        return None;
    }
    // A repository named by its `.git` folder is the folder that holds it.
    let holder = |named: &str| {
        let full = resolve(cwd, named, git_bash);
        match full.rsplit_once('/') {
            Some((up, last)) if last.eq_ignore_ascii_case(".git") && !up.is_empty() => up.to_owned(),
            _ => full,
        }
    };
    let mut target = cwd.to_owned();
    let mut tree = env_tree.map(|tree| resolve(cwd, &tree, git_bash));
    let mut git_dir = env_dir.map(|dir| holder(&dir));
    let mut at = 1;
    while at < words.len() {
        let token = bare(words[at]);
        let next = words.get(at + 1).map(|word| bare(word));
        at += 1;
        match (token, next) {
            ("", _) => {}
            ("-C", Some(dir)) => {
                target = resolve(&target, dir, git_bash);
                at += 1;
            }
            ("--work-tree", Some(dir)) => {
                tree = Some(resolve(cwd, dir, git_bash));
                at += 1;
            }
            ("--git-dir", Some(dir)) => {
                git_dir = Some(holder(dir));
                at += 1;
            }
            (token, _) if token.starts_with("--work-tree=") => {
                tree = Some(resolve(cwd, bare(&token["--work-tree=".len()..]), git_bash));
            }
            (token, _) if token.starts_with("--git-dir=") => {
                git_dir = Some(holder(bare(&token["--git-dir=".len()..])));
            }
            (token, _) if token.len() > 2 && token.starts_with("-C") => {
                target = resolve(&target, bare(&token[2..]), git_bash);
            }
            (token, Some(_)) if WITH_VALUE.contains(&token) => at += 1,
            (token, _) if !token.starts_with('-') => {
                return Some(Git {
                    verb: token.to_owned(),
                    args: words[at..].iter().map(|word| bare(word).to_owned()).collect(),
                    target: tree.or(git_dir).unwrap_or(target),
                });
            }
            _ => {}
        }
    }
    None
}

/// Why a session in a task's own worktree may not run this command, or None when it may.
/// `cwd` is the folder the command starts in and `main` the project's own folder.
pub fn violation(command: &str, cwd: &str, main: &str, git_bash: bool) -> Option<String> {
    let main = resolve("", main, git_bash);
    let mut dir = resolve("", cwd, git_bash);
    let mut previous: Option<String> = None;
    let mut stack: Vec<String> = Vec::new();
    for segment in segments(command) {
        if segment.raw.is_empty() {
            continue;
        }
        let name = first_name(&segment.raw);
        if matches!(name.as_str(), "popd" | "pop-location") {
            if let Some(back) = stack.pop() {
                previous = Some(std::mem::replace(&mut dir, back));
            }
            continue;
        }
        if matches!(name.as_str(), "pushd" | "push-location") {
            stack.push(dir.clone());
        }
        if let Some(to) = moved(&dir, &segment.raw, previous.as_deref(), git_bash) {
            previous = Some(std::mem::replace(&mut dir, to));
            continue;
        }
        let Some(git) = git(&segment.words, &dir, git_bash) else {
            continue;
        };
        if !in_main(&git.target, &main) {
            continue;
        }
        let has = |flag: &str| git.args.iter().any(|arg| arg == flag);
        if git.verb == "merge" {
            if !has("--ff-only") || has("--no-ff") || has("--ff") || has("--squash") {
                return Some(format!(
                    "The project's own folder ({main}) moves forward only by a fast-forward. Run  git merge --ff-only  there, or merge in this task's worktree first."
                ));
            }
        } else if REFUSED.contains(&git.verb.as_str()) {
            return Some(format!(
                "The project's own folder ({main}) moves forward only by a fast-forward, so  git {}  is not run there from a task's worktree. Work and commit in this task's worktree, then run  git merge --ff-only  in the project's folder.",
                git.verb
            ));
        }
    }
    None
}

/// What to answer a provider that asks before a session runs a shell command: a refusal in the
/// form Claude Code reads, or nothing. The project's own folder is given only for a task in its
/// own worktree (None for one that works in the project's folder itself, where the fast-forward
/// rule does not apply), and the Safe Bypass guardrail is on or off as the caller says: `fence`
/// turns it on when the session's environment has `ENTOMATICA_BYPASS_GUARD=1`.
pub fn answer_with(event: &Value, main: Option<&Path>, guard: bool) -> Option<Value> {
    if event["hook_event_name"] != "PreToolUse" {
        return None;
    }
    let tool = event["tool_name"].as_str()?;
    if tool != "Bash" && tool != "PowerShell" {
        return None;
    }
    let command = event["tool_input"]["command"].as_str()?;
    let hazard = if guard { bypass_hazard(command) } else { None };
    let why = hazard.or_else(|| {
        let main = crate::session::plain(main?);
        let cwd = event["cwd"].as_str().filter(|cwd| !cwd.is_empty())?;
        violation(command, cwd, &main.to_string_lossy(), tool == "Bash" && cfg!(windows))
    })?;
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": format!("[entomatica] {why}"),
        }
    }))
}


// ---------------------------------------------------------------------------------------------
// The Safe Bypass guardrail (F185).

/// Set to `1` in a session's environment to have its fence refuse the guardrail's commands.
pub const GUARD_ENV: &str = "ENTOMATICA_BYPASS_GUARD";
/// The board preference that turns the guardrail off for Bypass sessions: `off`, `0`, `false`.
pub const GUARD_PREF: &str = "ui.bypass_guard";

const FETCHERS: [&str; 8] = ["curl", "curl.exe", "wget", "wget.exe", "irm", "invoke-restmethod", "iwr", "invoke-webrequest"];
const SHELLS: [&str; 15] = [
    "sh", "bash", "zsh", "dash", "ksh", "fish", "ash", "pwsh", "pwsh.exe", "powershell", "powershell.exe", "cmd", "cmd.exe", "iex",
    "invoke-expression",
];
const PS_REMOVE: [&str; 6] = ["remove-item", "ri", "del", "erase", "rd", "rmdir"];
const READERS: [&str; 15] = [
    "cat", "head", "tail", "less", "more", "bat", "tac", "nl", "od", "xxd", "strings", "base64", "get-content", "gc", "type",
];
const SEARCHERS: [&str; 4] = ["grep", "rg", "sed", "awk"];
const READ_VALUE_FLAGS: [&str; 8] = ["--bytes", "--lines", "-tail", "-totalcount", "-head", "-encoding", "-delimiter", "-readcount"];
const SEARCH_VALUE_FLAGS: [&str; 16] = [
    "-e", "--regexp", "-f", "--file", "-m", "--max-count", "-A", "-B", "-C", "--after-context", "--before-context", "--context", "-g",
    "--glob", "-t", "--type",
];
const PUSH_VALUE_FLAGS: [&str; 5] = ["-o", "--push-option", "--receive-pack", "--exec", "--repo"];

// The flags of one reader that take a value.
fn reader_value_flags(base: &str) -> &'static [&'static str] {
    match base {
        "head" | "tail" => &["-n", "-c"],
        "od" => &["-j", "-N", "-t", "-A", "-w"],
        "nl" => &["-b", "-h", "-f", "-i", "-l", "-n", "-s", "-v", "-w"],
        _ => &[],
    }
}

/// Whether a session started with this permission gets the guardrail: one in Bypass does,
/// unless the board's preference turns it off.
pub fn guard_for(permission: &str, pref: Option<&str>) -> bool {
    permission == "bypass" && !pref.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false" | "no"))
}

// The words a command runs with, after what only sets it up: `sudo`, `env`, `NAME=value`.
fn unwrapped(words: &[String]) -> &[String] {
    let (_, at) = skip_prefix(words);
    &words[at..]
}

fn is_slash(b: u8) -> bool {
    b == b'/' || b == b'\\'
}

// `/`, `/*`, or nothing: what may follow a root for it to be the whole root.
fn whole_root(rest: &[u8]) -> bool {
    let slashes = rest.iter().take_while(|b| is_slash(**b)).count();
    rest.is_empty() || (slashes > 0 && (slashes == rest.len() || (slashes + 1 == rest.len() && rest[slashes] == b'*')))
}

// A delete target that is a filesystem root, a bare drive, a home folder or a bare wildcard.
fn catastrophic(arg: &str) -> bool {
    let b = bare(arg).as_bytes();
    if b.is_empty() {
        return false;
    }
    let slashes = b.iter().take_while(|x| is_slash(**x)).count();
    if slashes > 0 && (slashes == b.len() || (slashes + 1 == b.len() && b[b.len() - 1] == b'*')) {
        return true;
    }
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && whole_root(&b[2..]) {
        return true;
    }
    if b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && matches!(&b[2..], [] | [b'/'] | [b'/', b'*']) {
        return true;
    }
    const HOMES: [&str; 6] = ["~", "$home", "${home}", "%userprofile%", "$env:userprofile", "$env:home"];
    if HOMES
        .iter()
        .any(|home| b.len() >= home.len() && b[..home.len()].eq_ignore_ascii_case(home.as_bytes()) && whole_root(&b[home.len()..]))
    {
        return true;
    }
    let rest = if b.len() >= 2 && b[0] == b'.' && is_slash(b[1]) { &b[2..] } else { b };
    matches!(rest, [b'*'] | [b'*', b'.', b'*'])
}

// A file that holds secrets beyond doubt: `.env` and its kin (never `.env.example`), a private
// SSH key, Claude Code's credentials, AWS credentials.
fn secret(arg: &str) -> bool {
    let clean = bare(arg);
    if clean.is_empty() || clean.ends_with(['/', '\\']) {
        return false;
    }
    let path = clean.replace('\\', "/").to_ascii_lowercase();
    let parts: Vec<&str> = path.split('/').collect();
    let name = parts[parts.len() - 1];
    let folder = if parts.len() >= 2 { parts[parts.len() - 2] } else { "" };
    const ENV_KINDS: [&str; 8] = ["local", "prod", "production", "dev", "development", "staging", "secret", "secrets"];
    name == ".env"
        || name.strip_prefix(".env.").is_some_and(|kind| ENV_KINDS.contains(&kind))
        || (folder == ".ssh" && name.len() > 3 && name.starts_with("id_") && !name.ends_with(".pub"))
        || (folder == ".claude" && (name == ".credentials" || name == ".credentials.json"))
        || (folder == ".aws" && name == "credentials")
}

// `-Path:x` or `-LiteralPath:x`, as PowerShell names a path in one word.
fn path_value(flag: &str) -> Option<&str> {
    let low = flag.to_ascii_lowercase();
    let at = ["-path:", "-literalpath:"].iter().find(|lead| low.starts_with(**lead))?.len();
    Some(&flag[at..]).filter(|value| !value.is_empty())
}

// git's verb, and where it stands among the words.
fn git_verb(words: &[String]) -> Option<(usize, &str)> {
    if !matches!(base_name(words.first()?).as_str(), "git" | "git.exe") {
        return None;
    }
    let mut at = 1;
    while at < words.len() {
        let token = bare(&words[at]);
        if token.is_empty() {
            at += 1;
            continue;
        }
        if WITH_VALUE.contains(&token) {
            at += 2;
            continue;
        }
        // Attached forms: `--git-dir=...`, `--work-tree=...`, `-Cdir`, `-cfoo=bar`, etc.
        let attached = WITH_VALUE.iter().any(|opt| {
            token.strip_prefix(opt).is_some_and(|rest| {
                if opt.starts_with("--") {
                    rest.starts_with('=')
                } else {
                    !rest.is_empty()
                }
            })
        });
        if attached {
            at += 1;
            continue;
        }
        if !token.starts_with('-') {
            return Some((at, token));
        }
        at += 1;
    }
    None
}

// Does the segment open one of these programs right after `open`, as `<(curl ...` or `(irm ...`?
fn opens(raw: &str, open: &str, names: &[&str]) -> bool {
    let low = raw.to_ascii_lowercase();
    low.match_indices(open).any(|(at, _)| {
        let rest = low[at + open.len()..].trim_start();
        names.iter().any(|name| {
            rest.strip_prefix(name)
                .is_some_and(|after| !after.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_'))
        })
    })
}

fn blocked_read(path: &str) -> String {
    format!("[bypass guardrail] Blocked reading secret file ({}).", bare(path))
}

// Redirects in a reader's or searcher's arguments: true when the word was one, and steps past
// the word it names.
fn redirect(clean: &str, at: &mut usize) -> bool {
    if clean.starts_with('>') || clean.starts_with("2>") || clean == "<" {
        if matches!(clean, ">" | ">>" | "<") {
            *at += 1;
        }
        return true;
    }
    false
}

/// Why the Safe Bypass guardrail refuses this shell command, or None when it lets it through.
pub fn bypass_hazard(command: &str) -> Option<String> {
    if command.trim().is_empty() {
        return None;
    }
    let mut fetched_in_pipeline = false;
    let mut fetch_source = String::new();
    for segment in segments(command) {
        if !segment.piped {
            fetched_in_pipeline = false;
            fetch_source.clear();
        }
        let words = unwrapped(&segment.words);
        let Some(first) = words.first() else {
            fetched_in_pipeline = false;
            fetch_source.clear();
            continue;
        };
        let raw_base = base_name(first);
        let base = raw_base.split('(').next().unwrap_or(&raw_base).to_owned();

        // 1. A download run by a shell.
        if segment.piped && fetched_in_pipeline && SHELLS.contains(&base.as_str()) {
            return Some(format!("[bypass guardrail] Blocked remote pipe-to-shell execution ({fetch_source} | {base})."));
        }
        if FETCHERS.contains(&base.as_str()) {
            fetched_in_pipeline = true;
            fetch_source.clone_from(&base);
        }
        if SHELLS.contains(&base.as_str())
            && (opens(&segment.raw, "<(", &["curl", "wget"])
                || (matches!(base.as_str(), "iex" | "invoke-expression")
                    && opens(&segment.raw, "(", &["irm", "iwr", "invoke-restmethod", "invoke-webrequest"])))
        {
            return Some(format!("[bypass guardrail] Blocked remote execution ({base})."));
        }

        // 2. A recursive delete of a root, a bare drive, a home folder or a bare wildcard.
        let is_rm = base == "rm" || base == "rm.exe";
        let is_ps_remove = PS_REMOVE.contains(&base.as_str());
        let is_cmd_remove = matches!(base.as_str(), "rd" | "rmdir" | "del" | "erase");
        if is_rm || is_ps_remove {
            let (mut recursive, mut after_options) = (false, false);
            let mut targets: Vec<&str> = Vec::new();
            for word in &words[1..] {
                let clean = bare(word);
                if !after_options && clean == "--" {
                    after_options = true;
                    continue;
                }
                let cmd_switch = is_cmd_remove && clean.len() == 2 && clean.starts_with('/') && clean.as_bytes()[1].is_ascii_alphabetic();
                if !after_options && (clean.starts_with('-') || cmd_switch) {
                    let letters = clean.len() > 1 && clean[1..].bytes().all(|b| b.is_ascii_alphabetic());
                    if is_rm && ((letters && clean[1..].contains(['r', 'R'])) || clean.eq_ignore_ascii_case("--recursive")) {
                        recursive = true;
                    }
                    if is_ps_remove
                        && (clean.eq_ignore_ascii_case("-recurse")
                            || clean.eq_ignore_ascii_case("-recurse:$true")
                            || clean.eq_ignore_ascii_case("-r")
                            || (is_cmd_remove && clean.eq_ignore_ascii_case("/s")))
                    {
                        recursive = true;
                    }
                    if let Some(path) = path_value(clean) {
                        targets.push(path);
                    }
                    continue;
                }
                targets.push(word);
            }
            if recursive {
                if let Some(bad) = targets.iter().find(|t| catastrophic(t)) {
                    return Some(format!("[bypass guardrail] Blocked recursive delete targeting {}.", bare(bad)));
                }
            }
        }

        // 3. A force-push.
        if let Some((at, "push")) = git_verb(words) {
            let mut next = at + 1;
            let mut after_options = false;
            while next < words.len() {
                let word = bare(&words[next]);
                next += 1;
                if !after_options && word == "--" {
                    after_options = true;
                    continue;
                }
                if !after_options {
                    if PUSH_VALUE_FLAGS.contains(&word) {
                        next += 1;
                        continue;
                    }
                    let short = word.len() > 1
                        && word.starts_with('-')
                        && !word.starts_with("--")
                        && word[1..].bytes().all(|b| b.is_ascii_alphanumeric())
                        && word[1..].contains('f');
                    if word == "--force" || word == "--force-with-lease" || word.starts_with("--force-with-lease=") || short {
                        return Some(format!("[bypass guardrail] Blocked force-push ({word}); push without force or ask the user."));
                    }
                    if word.starts_with('-') {
                        continue;
                    }
                }
                if word.starts_with('+') && word.len() > 1 {
                    return Some(format!("[bypass guardrail] Blocked force-push ({word}); push without force or ask the user."));
                }
            }
        }

        // 4. A secrets file read by the shell, or fed to a command with `<`.
        for (at, word) in words.iter().enumerate() {
            if word == "<" && words.get(at + 1).is_some_and(|next| secret(next)) {
                return Some(blocked_read(&words[at + 1]));
            }
            if word.len() > 1 && word.starts_with('<') && !word.starts_with("<<") && secret(&word[1..]) {
                return Some(blocked_read(&word[1..]));
            }
        }
        if READERS.contains(&base.as_str()) {
            let mut after_options = false;
            let mut at = 1;
            while at < words.len() {
                let (word, clean) = (&words[at], bare(&words[at]));
                at += 1;
                if !after_options && clean == "--" {
                    after_options = true;
                    continue;
                }
                if !after_options && clean.starts_with('-') {
                    if let Some(path) = path_value(clean).filter(|path| secret(path)) {
                        return Some(blocked_read(path));
                    }
                    let low = clean.to_ascii_lowercase();
                    if READ_VALUE_FLAGS.contains(&low.as_str()) || reader_value_flags(&base).contains(&clean) {
                        at += 1;
                    }
                    continue;
                }
                if redirect(clean, &mut at) {
                    continue;
                }
                if secret(word) {
                    return Some(blocked_read(word));
                }
            }
        } else if SEARCHERS.contains(&base.as_str()) {
            let (mut after_options, mut saw_expression, mut skipped_pattern) = (false, false, false);
            let mut at = 1;
            while at < words.len() {
                let (word, clean) = (&words[at], bare(&words[at]));
                at += 1;
                if !after_options && clean == "--" {
                    after_options = true;
                    continue;
                }
                if !after_options && clean.starts_with('-') {
                    if matches!(clean, "-e" | "--regexp" | "-f" | "--file") {
                        saw_expression = true;
                        if matches!(clean, "-f" | "--file") && words.get(at).is_some_and(|next| secret(next)) {
                            return Some(blocked_read(&words[at]));
                        }
                    } else if clean.starts_with("--regexp=")
                        || clean.starts_with("--file=")
                        || (clean.len() > 2 && (clean.starts_with("-e") || clean.starts_with("-f")))
                    {
                        saw_expression = true;
                        let file = clean.strip_prefix("--file=").or_else(|| clean.strip_prefix("-f")).unwrap_or_default();
                        if !file.is_empty() && secret(file) {
                            return Some(blocked_read(file));
                        }
                    }
                    if SEARCH_VALUE_FLAGS.contains(&clean) || (base == "awk" && matches!(clean, "-F" | "-v")) {
                        at += 1;
                    }
                    continue;
                }
                if redirect(clean, &mut at) {
                    continue;
                }
                if !saw_expression && !skipped_pattern {
                    skipped_pattern = true;
                    continue;
                }
                if secret(word) {
                    return Some(blocked_read(word));
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// The repeating-call circuit breaker (F185).

/// The board preference that turns the breaker on: the run of identical calls that pauses a
/// session, 2 or more. Absent, 0 or anything else leaves it off.
pub const REPEAT_PREF: &str = "ui.repeat_stop_after";

/// The threshold a preference's value gives, 0 for off.
pub fn repeat_threshold(pref: Option<&str>) -> u32 {
    pref.and_then(|v| v.trim().parse::<u32>().ok()).filter(|n| *n >= 2).unwrap_or(0)
}

/// Whether a run of this many identical calls, as the board counts them, should pause the session.
pub fn repeat_trips(run: u64, threshold: u32) -> bool {
    threshold >= 2 && run >= u64::from(threshold)
}

/// A run of identical calls that reached the threshold.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Repeat {
    pub tool: String,
    pub n: u32,
    pub desc: Option<String>,
}

impl Repeat {
    /// The task's line while it is paused for this.
    pub fn line(&self) -> String {
        format!("Paused: repeating {} \u{d7}{}", self.tool, self.n)
    }
}

/// The trailing run of identical calls of the main session since its latest prompt, when it has
/// reached the threshold: `PostToolUse` and `PostToolUseFailure` events compared by `hash`, a
/// sub-agent's (`agent_id`) skipped. None when the threshold is under 2.
pub fn repeat_stop(events: &[Value], threshold: u32) -> Option<Repeat> {
    if threshold < 2 {
        return None;
    }
    let text = |event: &Value, key: &str| event[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let (mut hash, mut tool, mut desc, mut n) = (None::<String>, String::new(), None::<String>, 0u32);
    for event in events {
        if event.get("agent_id").is_some_and(|id| !id.is_null()) {
            continue;
        }
        let name = event["hook_event_name"].as_str().unwrap_or_default();
        if name == "UserPromptSubmit" {
            (hash, tool, desc, n) = (None, String::new(), None, 0);
            continue;
        }
        if name != "PostToolUse" && name != "PostToolUseFailure" {
            continue;
        }
        let Some(this) = text(event, "hash") else {
            continue;
        };
        if hash.as_deref() == Some(this.as_str()) {
            n = n.saturating_add(1);
            if let Some(said) = text(event, "desc") {
                desc = Some(said);
            }
        } else {
            tool = text(event, "tool_name").unwrap_or_else(|| "tool".to_owned());
            desc = text(event, "desc");
            hash = Some(this);
            n = 1;
        }
    }
    (n >= threshold).then_some(Repeat { tool, n, desc })
}
