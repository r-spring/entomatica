//! The worktree fast-forward fence: may a session in a task's own worktree run this command, or
//! would it change the project's own folder by something other than a fast-forward?
//!
//! The command line is read as its shell reads it (quotes, escapes, brackets, heredocs, comments),
//! and followed from command to command: the folder the shell is in, and the names it was given.
//! What it cannot know it lets through, since it guards against a slip and not against a trick:
//! a script file, a program that starts git itself, a folder worked out by another command. The
//! commands it is held to are the table in `tests/main_folder.rs`.
//!
//! Adapted from `mainCheckoutViolation`, `parseGitInvocation`, `unwrapPrefix`, `moved`,
//! `resolvePath` and `isMainCheckoutPath` in `hook/agent-fence.js` in r-spring/entomatical
//! `development/entomatica` at 1a7e7f0 (GNU GPL version 3, LICENSE), with the reader rewritten.
use crate::util::path::{forward, user_home};
use std::{collections::BTreeMap, env, fs, path::Path};

const REFUSED: [&str; 23] = [
    "commit", "stash", "reset", "checkout", "switch", "restore", "clean", "rebase", "cherry-pick", "revert", "add", "rm",
    "mv", "pull", "apply", "am", "update-ref", "read-tree", "update-index", "checkout-index", "symbolic-ref", "bisect", "sparse-checkout",
];
const WITH_VALUE: [&str; 3] = ["--namespace", "--config-env", "--super-prefix"];
/// Programs that run the command after them, with their flags that take a word of their own.
const WRAPPERS: [(&str, &[&str]); 14] = [
    ("env", &["-u", "-C", "--chdir", "--unset"]), ("command", &[]), ("builtin", &[]), ("exec", &["-a"]), ("sudo", &["-u", "-g"]),
    ("nohup", &[]), ("setsid", &[]), ("winpty", &[]), ("time", &["-f", "-o"]), ("nice", &["-n"]), ("ionice", &["-c", "-n"]),
    ("stdbuf", &["-i", "-o", "-e"]), ("timeout", &["-k", "-s"]), ("xargs", &["-n", "-P", "-I", "-L", "-d", "-a", "-s", "-E"]),
];
/// Words of the shell itself that stand before a command.
const LEADS: [&str; 9] = ["if", "then", "else", "elif", "while", "until", "do", "!", "{"];
const MOVES: [&str; 6] = ["cd", "pushd", "sl", "chdir", "set-location", "push-location"];
/// How deep brackets are followed, and shells that are given a command to run.
const DEEPEST: usize = 32;
const SHELLS_DEEP: usize = 4;
/// No folder has a longer name, so a longer value is not followed. A name can be given twice itself.
const LONGEST: usize = 8192;

/// What escapes a character, what ends a string and which brackets hold commands of their own
/// differ between the two.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shell { Bash, PowerShell }

struct Segment {
    /// As the shell reads them, without their quotes. What a `$( )` gives is not known: `$()`.
    words: Vec<String>,
    /// The brackets it stands in, by number, the outermost first.
    inside: Vec<usize>,
    /// The text of its heredocs.
    text: String,
}

struct Heredoc { end: String, tabs: bool, quoted: bool, of: usize }

/// One command while it is read.
#[derive(Default)]
struct Part { words: Vec<String>, word: Option<String>, docs: Vec<usize> }

impl Part {
    fn push(&mut self, ch: char) { self.word.get_or_insert_with(String::new).push(ch); }
    fn add(&mut self, text: &str) { self.word.get_or_insert_with(String::new).push_str(text); }
    fn end_word(&mut self) { self.words.extend(self.word.take()); }
}

struct Reader {
    chars: Vec<char>,
    at: usize,
    shell: Shell,
    out: Vec<Segment>,
    inside: Vec<usize>,
    groups: usize,
    /// The heredocs named on this line, whose text starts on the next.
    heredocs: Vec<Heredoc>,
    /// Which command each heredoc is given to, by the heredoc's number.
    given: Vec<Option<usize>>,
    /// Something that needs an end had none, so no other is looked for.
    unended: bool,
}

impl Reader {
    fn next(&self, ahead: usize) -> char { self.chars.get(self.at + ahead).copied().unwrap_or('\0') }

    /// Ends a command at this place, and steps over what separates it from the next one.
    fn end(&mut self, part: &mut Part, separator: usize) {
        part.end_word();
        let Part { words, docs, .. } = std::mem::take(part);
        if !words.is_empty() {
            for doc in docs { self.given[doc] = Some(self.out.len()); }
            self.out.push(Segment { words, inside: self.inside.clone(), text: String::new() });
        }
        self.at += separator;
    }

    /// The commands in a pair of brackets, or between backticks, from behind the first of them.
    fn nested(&mut self, close: char) {
        if self.inside.len() >= DEEPEST { return; }
        self.groups += 1;
        self.inside.push(self.groups);
        self.commands(Some(close));
        self.inside.pop();
    }

    /// Steps over `((...))` from its first bracket when that is arithmetic: its two last brackets
    /// stand together. `((a); b)` is two subshells.
    fn arithmetic(&mut self) -> bool {
        if self.unended || self.inside.len() >= DEEPEST { return false; }
        let (mut depth, mut inner) = (0, None);
        for at in self.at..self.chars.len() {
            match self.chars[at] {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 1 && inner.is_none() { inner = Some(at); }
                    if depth == 0 {
                        let math = inner == Some(at - 1);
                        if math { self.at = at + 1; }
                        return math;
                    }
                }
                _ => {}
            }
        }
        self.unended = true;
        false
    }

    /// A `$` and what belongs to it.
    fn dollar(&mut self, part: &mut Part) {
        match self.next(1) {
            '(' => {
                self.at += 1;
                if !(self.shell == Shell::Bash && self.next(1) == '(' && self.arithmetic()) {
                    self.at += 1;
                    self.nested(')');
                }
                part.add("$()");
            }
            '{' => while let Some(ch) = self.chars.get(self.at).copied() {
                self.at += 1;
                part.push(ch);
                if ch == '}' { break; }
            },
            _ => { part.push('$'); self.at += 1; }
        }
    }

    /// The rest of a string in single quotes. `escapes` for Bash's `$'...'`.
    fn single(&mut self, part: &mut Part, escapes: bool) {
        part.add("");
        while let Some(ch) = self.chars.get(self.at).copied() {
            self.at += 1;
            match ch {
                '\\' if escapes => { part.push(self.next(0)); self.at += 1; }
                '\'' if self.shell == Shell::PowerShell && self.next(0) == '\'' => { part.push('\''); self.at += 1; }
                '\'' => return,
                ch => part.push(ch),
            }
        }
    }

    /// The rest of a string in double quotes, with the commands in it. The text of a heredoc is
    /// read the same way, only that no quote ends it.
    fn double(&mut self, part: &mut Part, heredoc: bool) {
        part.add("");
        let bash = self.shell == Shell::Bash;
        while let Some(ch) = self.chars.get(self.at).copied() {
            match ch {
                '"' if !heredoc && !bash && self.next(1) == '"' => { part.push('"'); self.at += 2; }
                '"' if !heredoc => { self.at += 1; return; }
                '\\' if bash && matches!(self.next(1), '"' | '\\' | '$' | '`' | '\n') => {
                    if self.next(1) != '\n' { part.push(self.next(1)); }
                    self.at += 2;
                }
                '`' if bash => { self.at += 1; self.nested('`'); part.add("$()"); }
                '`' => {
                    if self.next(1) != '\n' { part.push(self.next(1)); }
                    self.at += 2;
                }
                '$' if self.next(1) == '(' => self.dollar(part),
                ch => { part.push(ch); self.at += 1; }
            }
        }
    }

    /// The word that ends a heredoc, from behind its `<<`.
    fn heredoc(&mut self, part: &mut Part) {
        let tabs = self.next(0) == '-';
        self.at += usize::from(tabs);
        while matches!(self.next(0), ' ' | '\t') { self.at += 1; }
        let (mut end, mut quoted) = (String::new(), false);
        while let Some(ch) = self.chars.get(self.at).copied() {
            match ch {
                '\'' | '"' => {
                    quoted = true;
                    self.at += 1;
                    while let Some(inner) = self.chars.get(self.at).copied().filter(|inner| *inner != ch) { end.push(inner); self.at += 1; }
                    self.at += 1;
                }
                '\\' => { quoted = true; self.at += 1; }
                ch if ch.is_whitespace() || ";|&()<>".contains(ch) => break,
                ch => { end.push(ch); self.at += 1; }
            }
        }
        if end.is_empty() { return; }
        part.docs.push(self.given.len());
        self.heredocs.push(Heredoc { end, tabs, quoted, of: self.given.len() });
        self.given.push(None);
    }

    /// The line from this place, and where the next one starts.
    fn line(&self, from: usize) -> (String, usize) {
        let length = self.chars[from..].iter().take_while(|ch| **ch != '\n').count();
        let line: String = self.chars[from..from + length].iter().collect();
        (line.trim_end_matches('\r').to_owned(), from + length + 1)
    }

    /// The text of the heredocs the line before named. It is no command, but for the `$( )` in it.
    fn over_heredocs(&mut self) {
        for doc in std::mem::take(&mut self.heredocs) {
            let (mut from, mut text) = (self.at, String::new());
            loop {
                if self.unended { return; }
                if from >= self.chars.len() { self.unended = true; return; }
                let (line, after) = self.line(from);
                from = after;
                if (if doc.tabs { line.trim_start_matches('\t') } else { &line }) == doc.end { break; }
                text.push_str(&line);
                text.push('\n');
            }
            self.at = from.min(self.chars.len());
            if !doc.quoted && (text.contains("$(") || text.contains('`')) && self.inside.len() < DEEPEST {
                let mut within = Reader { chars: text.chars().collect(), at: 0, inside: self.inside.clone(), groups: self.groups, ..Reader::new(self.shell) };
                within.double(&mut Part::default(), true);
                self.groups = within.groups;
                // Numbers in `given` count commands, so what is found here goes to the end.
                self.out.append(&mut within.out);
            }
            if let Some(segment) = self.given[doc.of].and_then(|at| self.out.get_mut(at)) { segment.text.push_str(&text); }
        }
    }

    /// PowerShell's `@'` or `@"` with its text on the lines below, or false when this is none.
    fn here_string(&mut self, part: &mut Part) -> bool {
        let quote = self.next(1);
        if self.unended || !matches!(quote, '\'' | '"') { return false; }
        let (rest, mut from) = self.line(self.at + 2);
        if !rest.trim().is_empty() { return false; }
        let mut text = String::new();
        while from < self.chars.len() {
            if self.chars[from..].starts_with(&[quote, '@']) {
                self.at = from + 2;
                part.add(&text);
                return true;
            }
            let (line, after) = self.line(from);
            text.push_str(&line);
            text.push('\n');
            from = after;
        }
        self.unended = true;
        false
    }

    /// Reads commands to the bracket or backtick that ends them, and over it, or to the end.
    fn commands(&mut self, close: Option<char>) {
        let bash = self.shell == Shell::Bash;
        // `own` counts brackets that belong to a word, as in `name()` and `list=(a b)`.
        let (mut part, mut own) = (Part::default(), 0);
        while let Some(ch) = self.chars.get(self.at).copied() {
            if own == 0 && close == Some(ch) { self.end(&mut part, 1); return; }
            let next = self.next(1);
            match ch {
                '\r' if next == '\n' => self.at += 1,
                '\n' => { self.end(&mut part, 1); self.over_heredocs(); }
                ' ' | '\t' => { part.end_word(); self.at += 1; }
                // `2>&1` and `>|` are redirects.
                '&' | '|' if part.word.as_ref().is_some_and(|word| word.ends_with(['>', '<'])) => { part.push(ch); self.at += 1; }
                '&' if next == '>' => { part.end_word(); part.push('&'); self.at += 1; }
                ';' => self.end(&mut part, 1),
                '&' | '|' => self.end(&mut part, if next == ch || next == '&' { 2 } else { 1 }),
                '#' if part.word.is_none() => while !matches!(self.next(0), '\n' | '\0') { self.at += 1; },
                '<' if !bash && next == '#' => {
                    self.at += 2;
                    while self.at < self.chars.len() && !(self.next(0) == '#' && self.next(1) == '>') { self.at += 1; }
                    self.at += 2;
                }
                '<' | '>' if bash && next == '(' => { self.at += 2; self.nested(')'); part.add("$()"); }
                '<' if bash && next == '<' && self.next(2) != '<' => { part.end_word(); self.at += 2; self.heredoc(&mut part); }
                '<' | '>' => {
                    let numbered = |word: &String| word.bytes().all(|b| b.is_ascii_digit() || b"&*<>".contains(&b));
                    if !part.word.as_ref().is_some_and(numbered) { part.end_word(); }
                    part.push(ch);
                    self.at += 1;
                }
                '\'' => { self.at += 1; self.single(&mut part, false); }
                '"' => { self.at += 1; self.double(&mut part, false); }
                '`' if bash => { self.at += 1; self.nested('`'); part.add("$()"); }
                // What escapes the end of a line carries the command on. A backslash before a letter
                // is one of a Windows path, which Bash would not take but its writer meant.
                '\\' | '`' if (ch == '\\') == bash => match next {
                    '\n' => self.at += 2,
                    '\r' if self.next(2) == '\n' => self.at += 3,
                    next if bash && (next.is_ascii_alphanumeric() || next == '\0')
                        && (cfg!(windows) || part.word.as_deref().is_some_and(has_drive)) => { part.push('\\'); self.at += 1; }
                    next => { part.push(next); self.at += 2; }
                },
                '$' if bash && next == '\'' => { self.at += 2; self.single(&mut part, true); }
                '$' => self.dollar(&mut part),
                '@' if !bash && self.here_string(&mut part) => {}
                '(' if bash && part.word.is_some() => { own += 1; part.push(ch); self.at += 1; }
                '(' if bash && next == '(' && self.arithmetic() => part.add("()"),
                '(' => { self.at += 1; self.nested(')'); part.add("()"); }
                ')' if own > 0 => { own -= 1; part.push(ch); self.at += 1; }
                ')' => self.end(&mut part, 1),
                '{' | '}' if !bash => self.end(&mut part, 1),
                ch => { part.push(ch); self.at += 1; }
            }
        }
        self.end(&mut part, 0);
    }

    fn new(shell: Shell) -> Self {
        Self { chars: Vec::new(), at: 0, shell, out: Vec::new(), inside: Vec::new(), groups: 0, heredocs: Vec::new(), given: Vec::new(), unended: false }
    }
}

/// A command line as the commands it runs one after another, those in brackets before the one they
/// stand in. What a heredoc, a here-string or a comment says is no command.
fn segments(command: &str, shell: Shell) -> Vec<Segment> {
    let mut reader = Reader { chars: command.chars().collect(), ..Reader::new(shell) };
    reader.commands(None);
    reader.out
}

/// A program's name without its folder and `.exe`.
fn program(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase();
    name.strip_suffix(".exe").map(str::to_owned).unwrap_or(name)
}

fn has_drive(path: &str) -> bool { matches!(path.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic()) }

/// A full path with its `.` and `..` worked out, in forward slashes. Nothing is read from disk.
fn resolve(base: &str, to: &str, shell: Shell) -> String {
    // Fast path for plain relative segments so repeated `cd a;` avoids O(N^2) splitting of `base`.
    if !to.is_empty()
        && !to.starts_with(['~', '/', '\\'])
        && !has_drive(to)
        && !to.contains('\\')
        && !to.contains("..")
        && !to.contains("//")
        && to != "."
        && !to.starts_with("./")
        && !to.ends_with("/.")
        && !to.contains("/./")
        && !base.contains('\\')
        && (base == "/" || (!base.is_empty() && !base.ends_with('/')))
    {
        let trimmed = to.trim_end_matches('/');
        if !trimmed.is_empty() {
            return if base == "/" { format!("/{trimmed}") } else { format!("{base}/{trimmed}") };
        }
    }
    let to = match (to.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with(['/', '\\'])), to.as_bytes()) {
        (Some(rest), _) => format!("{}{rest}", user_home().map(|home| forward(&home)).unwrap_or_default()),
        // `/c/Users`, as Git Bash writes a drive.
        (_, [b'/', drive, rest @ ..]) if cfg!(windows) && shell == Shell::Bash && drive.is_ascii_alphabetic() && matches!(rest, [] | [b'/', ..]) => {
            format!("{}:/{}", *drive as char, &to[2..])
        }
        _ => super::strip_verbatim_prefix(to).to_owned(),
    }.replace('\\', "/");
    let base = super::strip_verbatim_prefix(base).replace('\\', "/");
    let joined = if has_drive(&to) {
        to
    } else if to.starts_with('/') {
        // `\work` is on the drive the shell is on.
        format!("{}{to}", if shell == Shell::PowerShell && has_drive(&base) && !to.starts_with("//") { &base[..2] } else { "" })
    } else {
        format!("{base}/{to}")
    };
    let (root, rest) = if has_drive(&joined) { joined.split_at(2) } else { ("", joined.as_str()) };
    let mut parts = Vec::new();
    for part in rest.split('/') {
        match part { "" | "." => {} ".." => { parts.pop(); } part => parts.push(part) }
    }
    format!("{root}/{}", parts.join("/"))
}

/// Has this folder a checkout of its own: a git worktree, or a repository? A submodule is part of
/// the project it is in.
fn own_checkout(dir: &Path) -> bool {
    let git = dir.join(".git");
    git.is_dir() || fs::read_to_string(&git).is_ok_and(|text| {
        text.trim().strip_prefix("gitdir:").is_some_and(|named| named.trim().replace('\\', "/").rsplit('/').nth(1) == Some("worktrees"))
    })
}

/// Does git, run in this folder, work on the project's own checkout?
fn in_main(dir: &str, main: &str) -> bool {
    let key = |path: &str| {
        let path = path.trim_end_matches('/');
        if cfg!(any(windows, target_os = "macos")) { path.to_lowercase() } else { path.to_owned() }
    };
    let beneath = |dir: &str, main: &str| -> Option<String> {
        let (dir, main) = (key(dir), key(main));
        if dir == main { return Some(String::new()); }
        dir.strip_prefix(&format!("{main}/")).map(str::to_owned)
    };
    // The same folder may go by another name: a link to it, or a short name of Windows.
    let named = beneath(dir, main).map(|rest| (dir.to_owned(), rest)).or_else(|| {
        let real = |path: &str| Some(resolve("", &fs::canonicalize(path).ok()?.to_string_lossy(), Shell::PowerShell));
        let (dir, main) = (real(dir)?, real(main)?);
        beneath(&dir, &main).map(|rest| (dir, rest))
    });
    let Some((dir, rest)) = named else { return false };
    if rest.is_empty() { return true; }
    let dir = Path::new(&dir);
    if dir.is_dir() { return !dir.ancestors().take(rest.split('/').count()).any(own_checkout); }
    let mut parts = rest.split('/');
    !(parts.next() == Some(".entomatica") && parts.next() == Some("worktrees") && parts.next().is_some())
}

/// Where a shell is while it runs a command line, and what was given a name there. A variable of
/// the environment is named `env:` and its name in small letters.
#[derive(Clone, Default)]
struct Place { dir: String, previous: Option<String>, stack: Vec<String>, named: BTreeMap<String, String> }

impl Place {
    fn go(&mut self, to: String) {
        if to.len() < LONGEST { self.previous = Some(std::mem::replace(&mut self.dir, to)); }
    }

    /// A variable's value: one this command line set, or one of the session's own.
    fn value(&self, name: &str, of_env: bool, shell: Shell) -> Option<String> {
        if if shell == Shell::Bash { name == "PWD" } else { name.eq_ignore_ascii_case("PWD") } { return Some(self.dir.clone()); }
        if name == "OLDPWD" { return self.previous.clone(); }
        let low = name.to_ascii_lowercase();
        let outer = || {
            let key = if shell == Shell::Bash { format!("env:{name}") } else { format!("env:{low}") };
            self.named.get(&key).cloned().or_else(|| env::var(name).ok())
        };
        match shell {
            Shell::Bash => self.named.get(name).cloned().or_else(outer),
            Shell::PowerShell if of_env => outer(),
            Shell::PowerShell => self.named.get(&low).cloned().or_else(|| (low == "home").then(user_home).flatten().map(|home| forward(&home))),
        }
    }

    /// A word with the variables in it that have a known value: `$NAME`, `${NAME}`, `$env:NAME`.
    fn expand(&self, word: &str, shell: Shell) -> String {
        let (mut out, mut rest) = (String::new(), word);
        while let Some(at) = rest.find('$') {
            out.push_str(&rest[..at]);
            rest = &rest[at + 1..];
            let braced = rest.starts_with('{');
            let body = &rest[usize::from(braced)..];
            let of_env = shell == Shell::PowerShell && body.get(..4).is_some_and(|lead| lead.eq_ignore_ascii_case("env:"));
            let body = &body[if of_env { 4 } else { 0 }..];
            let (name, after) = body.split_at(body.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'_').count());
            let after = if braced { after.strip_prefix('}') } else { Some(after) };
            match after.filter(|_| !name.is_empty() && out.len() < LONGEST).and_then(|after| Some((self.value(name, of_env, shell)?, after))) {
                Some((value, after)) => { out.push_str(&value); rest = after; }
                None => out.push('$'),
            }
        }
        out.push_str(rest);
        out
    }

    /// Takes the names a command gives values to, and leaves the command that stands behind them:
    /// PowerShell's `$out = git ...` keeps what git says. False when the command does no more.
    fn take_names(&mut self, words: &mut Vec<String>, shell: Shell) -> bool {
        let Some(first) = words.first().cloned() else { return false };
        if shell == Shell::PowerShell {
            let Some(name) = first.strip_prefix('$') else { return true };
            // `$out=git` and `$out =git` are read as `$out = git`.
            let (name, glued, used) = match name.split_once('=') {
                Some((name, rest)) => (name, rest.to_owned(), 1),
                None => match words.get(1).and_then(|sign| sign.split_once('=')).filter(|(sign, _)| matches!(*sign, "" | "+" | "??")) {
                    Some((_, rest)) => (name, rest.to_owned(), 2),
                    None => return true,
                },
            };
            words.drain(..used);
            if !glued.is_empty() { words.insert(0, glued); }
            let value = words.first().map(|word| self.expand(word, shell)).filter(|value| value.len() < LONGEST).unwrap_or_default();
            self.named.insert(name.trim_end_matches(['+', '?']).to_ascii_lowercase(), value);
            return true;
        }
        let keeps = matches!(first.as_str(), "export" | "local" | "readonly" | "declare" | "typeset");
        let given = &words[usize::from(keeps)..];
        if !keeps && !given.iter().all(|word| assignment(word).is_some()) { return true; }
        for (name, value) in given.iter().filter_map(|word| assignment(word)).map(|(name, value)| (name.to_owned(), value.to_owned())).collect::<Vec<_>>() {
            let value = Some(self.expand(&value, shell)).filter(|value| value.len() < LONGEST).unwrap_or_default();
            let outer = if shell == Shell::Bash { format!("env:{name}") } else { format!("env:{}", name.to_ascii_lowercase()) };
            if first == "export" || self.named.contains_key(&outer) { self.named.insert(outer, value.clone()); }
            self.named.insert(name, value);
        }
        // `export NAME`, of a name given its value before.
        if first == "export" {
            for name in given {
                let outer = if shell == Shell::Bash { format!("env:{name}") } else { format!("env:{}", name.to_ascii_lowercase()) };
                if let Some(value) = self.named.get(name).cloned() { self.named.insert(outer, value); }
            }
        }
        false
    }

    /// `unset NAME`, `Remove-Item Env:NAME`.
    fn forget(&mut self, words: &[String]) {
        let bash = words[0] == "unset";
        if !bash && !matches!(words[0].to_ascii_lowercase().as_str(), "remove-item" | "ri" | "rm" | "del") { return; }
        for word in &words[1..] {
            let low = word.to_ascii_lowercase();
            if bash { self.named.remove(word); self.named.remove(&format!("env:{word}")); }
            else if let Some(name) = low.strip_prefix("env:") { self.named.remove(&format!("env:{}", name.trim_start_matches(['\\', '/']))); }
        }
    }
}

/// `NAME=value`, as Bash sets a variable.
fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let fits = !name.starts_with(|c: char| c.is_ascii_digit()) && !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    fits.then_some((name, value))
}

/// A command's words without its redirects.
fn without_redirects(words: Vec<String>) -> Vec<String> {
    let (mut out, mut words) = (Vec::with_capacity(words.len()), words.into_iter());
    while let Some(word) = words.next() {
        let sign = word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&' || c == '*');
        if !sign.starts_with(['<', '>']) { out.push(word); }
        else if sign.trim_start_matches(['<', '>', '|', '&']).is_empty() { words.next(); }
    }
    out
}

/// What stands before a command: variables set for it alone, and the folder `env -C` runs it in.
#[derive(Default)]
struct Before { envs: Vec<(String, String)>, dir: Option<String> }

/// Steps over the shell's own words, assignments, and programs that run the command after them.
fn command_of(words: &[String]) -> (Before, &[String]) {
    let (mut before, mut at) = (Before::default(), 0);
    while let Some(word) = words.get(at) {
        if LEADS.contains(&word.as_str()) || (word.ends_with("()") && word.len() > 2 && !word.contains('$')) {
            at += 1;
        } else if word == "function" {
            at += 2;
        } else if let Some((name, value)) = assignment(word) {
            before.envs.push((name.to_owned(), value.to_owned()));
            at += 1;
        } else if let Some((wrapper, valued)) = WRAPPERS.iter().find(|(name, _)| *name == program(word)) {
            at += 1;
            while let Some(flag) = words.get(at).filter(|word| word.starts_with('-')) {
                at += 1;
                if *wrapper == "env" {
                    if let Some(dir) = flag.strip_prefix("--chdir=") { before.dir = Some(dir.to_owned()); }
                    if matches!(flag.as_str(), "-C" | "--chdir") { before.dir = words.get(at).cloned(); }
                }
                if valued.contains(&flag.as_str()) { at += 1; }
            }
            // How long it may take.
            if *wrapper == "timeout" && words.get(at).is_some_and(|word| word.starts_with(|c: char| c.is_ascii_digit())) { at += 1; }
        } else {
            break;
        }
    }
    (before, &words[at.min(words.len())..])
}

/// Where `cd`, `pushd` or `Set-Location` leaves the shell, or None when the command is none of them.
fn moved(words: &[String], place: &Place, shell: Shell) -> Option<String> {
    let name = words.first()?.to_ascii_lowercase();
    if shell == Shell::PowerShell && name == "cd.." { return Some(resolve(&place.dir, "..", shell)); }
    if !MOVES.contains(&name.as_str()) { return None; }
    let mut to = Vec::new();
    let mut rest = words[1..].iter();
    while let Some(word) = rest.next() {
        let low = word.to_ascii_lowercase();
        if matches!(low.as_str(), "-erroraction" | "-ea" | "-stackname") { rest.next(); }
        else if word == "-" || !(word.starts_with('-') || low == "/d") { to.push(word.as_str()); }
    }
    Some(match to.join(" ").as_str() {
        "" if name == "cd" => resolve(&place.dir, "~", shell),
        "" => place.dir.clone(),
        "-" => place.previous.clone().unwrap_or_else(|| place.dir.clone()),
        // One folder down, by its plain name. A line of thousands of these is read in no time.
        to if !to.contains(['/', '\\', ':', '~']) && !matches!(to, "." | "..") => {
            if place.dir.len() + 1 + to.len() >= LONGEST { return None; }
            format!("{}/{to}", place.dir.trim_end_matches('/'))
        }
        to => {
            if !to.starts_with(['~', '/', '\\']) && !has_drive(to) && !to.contains("..") && place.dir.len() + 1 + to.len() >= LONGEST {
                return None;
            }
            resolve(&place.dir, to, shell)
        }
    })
}

/// The command line a shell is started with, and what reads it: `bash -c "..."`, `eval ...`,
/// `pwsh -Command ...`, `cmd /c ...`, or a heredoc given to a shell that is given nothing else.
fn handed(words: &[String], text: &str, shell: Shell) -> Option<(String, Shell)> {
    let whole = |rest: &[String]| match rest {
        [] => None,
        [one] => Some(one.clone()),
        rest => Some(rest.iter().map(|word| if word.contains(char::is_whitespace) { format!("\"{word}\"") } else { word.clone() }).collect::<Vec<_>>().join(" ")),
    };
    let after = |is: &dyn Fn(&str) -> bool| words.iter().skip(1).position(|word| is(&word.to_ascii_lowercase())).and_then(|at| whole(&words[at + 2..]));
    match program(words.first()?).as_str() {
        "eval" => Some((words[1..].join(" "), shell)),
        "iex" | "invoke-expression" => Some((whole(words[1..].strip_prefix(&["-Command".to_owned()]).unwrap_or(&words[1..]))?, Shell::PowerShell)),
        "sh" | "bash" | "zsh" | "dash" | "ksh" => {
            let mut at = 1;
            while let Some(flag) = words.get(at).filter(|word| word.starts_with(['-', '+']) && word.len() > 1) {
                at += 1;
                if !flag.starts_with("--") && flag.contains('c') { return words.get(at).map(|command| (command.clone(), Shell::Bash)); }
                if matches!(flag.as_str(), "-o" | "+o" | "-O" | "+O") { at += 1; }
            }
            (words.len() <= at && !text.is_empty()).then(|| (text.to_owned(), Shell::Bash))
        }
        "pwsh" | "powershell" => Some((after(&|flag| matches!(flag, "-command" | "-c"))?, Shell::PowerShell)),
        "cmd" => Some((after(&|flag| matches!(flag, "/c" | "/k" | "//c" | "//k"))?, Shell::PowerShell)),
        _ => None,
    }
}

struct Git {
    verb: String,
    args: Vec<String>,
    /// The checkouts it works on: the folder it runs in, or the ones it is given by name.
    targets: Vec<String>,
}

/// A git command's verb, its arguments, and the checkouts it works on.
fn git(words: &[String], before: &Before, place: &Place, shell: Shell) -> Option<Git> {
    if program(words.first()?) != "git" { return None; }
    let set = |name: &str| {
        let env_key = if shell == Shell::Bash { format!("env:{name}") } else { format!("env:{}", name.to_ascii_lowercase()) };
        before.envs.iter().rev().find(|(key, _)| key == name).map(|(_, value)| value.clone())
            .or_else(|| place.named.get(&env_key).cloned()).filter(|value| !value.is_empty())
    };
    let (mut tree, mut git_dir, mut aliases) = (set("GIT_WORK_TREE"), set("GIT_DIR"), Vec::new());
    let mut target = before.dir.as_ref().map_or_else(|| place.dir.clone(), |dir| resolve(&place.dir, dir, shell));
    let mut at = 1;
    let verb = loop {
        let token = words.get(at)?.as_str();
        let next = words.get(at + 1);
        at += 1;
        let (flag, value) = match token.split_once('=').filter(|(flag, _)| flag.starts_with("--")) {
            Some((flag, value)) => (flag, Some(value.to_owned())),
            None if matches!(token, "-C" | "-c" | "--work-tree" | "--git-dir") || WITH_VALUE.contains(&token) => { at += 1; (token, next.cloned()) }
            None if token.starts_with("-C") || token.starts_with("-c") => (&token[..2], Some(token[2..].to_owned())),
            None if token.starts_with('-') || token.is_empty() => continue,
            None => break token.to_owned(),
        };
        match (flag, value) {
            ("-C", Some(dir)) => target = resolve(&target, &dir, shell),
            ("--work-tree", value) => tree = value,
            ("--git-dir", value) => git_dir = value,
            ("-c", Some(config)) => aliases.push(config),
            _ => {}
        }
    };
    // Both are named from the folder git is told to go to first. A repository named by its `.git`
    // folder is the folder that holds it. The record a worktree has in there is that worktree's.
    let mut targets: Vec<String> = tree.iter().map(|tree| resolve(&target, tree, shell)).collect();
    if let Some(named) = &git_dir {
        let full = resolve(&target, named, shell);
        let mut ends = full.rsplit('/');
        let (last, up, above) = (ends.next().unwrap_or_default(), ends.next(), ends.next());
        if last.eq_ignore_ascii_case(".git") { targets.push(full[..full.len() - 4].trim_end_matches('/').to_owned()); }
        else if !(up == Some("worktrees") && above.is_some_and(|part| part.eq_ignore_ascii_case(".git"))) { targets.push(full); }
    } else if targets.is_empty() {
        targets.push(target);
    }
    let mut args = words[at..].to_vec();
    let alias = aliases.iter().rev().find_map(|config| {
        let (key, value) = config.split_once('=')?;
        key.trim().eq_ignore_ascii_case(&format!("alias.{verb}")).then(|| value.trim().to_owned())
    });
    let verb = match alias {
        // One that runs a command of its own may do anything there.
        Some(own) if own.starts_with('!') => own,
        Some(own) => {
            let mut own = own.split_whitespace().map(str::to_owned);
            let verb = own.next().unwrap_or(verb);
            args.splice(0..0, own);
            verb
        }
        None => verb,
    };
    Some(Git { verb, args, targets })
}

/// A form of a refused verb that only looks: `git stash list`, `git clean -n`.
fn only_looks(git: &Git) -> bool {
    let has = |flags: &[&str]| git.args.iter().any(|arg| flags.contains(&arg.as_str()));
    let first = git.args.first().map_or("", String::as_str);
    let named = git.args.iter().filter(|arg| !arg.starts_with('-')).count();
    has(&["--help"]) || match git.verb.as_str() {
        "stash" => matches!(first, "list" | "show" | "create"),
        "add" | "clean" | "rm" | "mv" => has(&["--dry-run"]) || git.args.iter().take_while(|arg| *arg != "--")
            .any(|arg| arg.strip_prefix('-').is_some_and(|letters| !letters.starts_with('-') && letters.split('e').next().is_some_and(|own| own.contains('n')))),
        "commit" | "pull" => has(&["--dry-run"]),
        "apply" => has(&["--check", "--stat", "--numstat", "--summary"]) && !has(&["--apply"]),
        "symbolic-ref" => named < 2 && !has(&["-d", "--delete"]),
        "bisect" => matches!(first, "log" | "view" | "visualize" | "terms"),
        "sparse-checkout" => first == "list",
        "update-index" => git.args.iter().all(|arg| matches!(arg.as_str(), "--refresh" | "--really-refresh" | "-q")),
        _ => false,
    }
}

/// Why git may not run this in the project's own folder, or None when it may.
fn refused(git: &Git, main: &str) -> Option<String> {
    let has = |flag: &str| git.args.iter().any(|arg| arg == flag);
    if git.verb == "merge" {
        return (!has("--ff-only") || has("--no-ff") || has("--ff") || has("--squash")).then(|| format!(
            "The project's own folder ({main}) moves forward only by a fast-forward. Run  git merge --ff-only  there, or merge in this task's worktree first."
        ));
    }
    if git.verb.starts_with('!') {
        return Some(format!("The project's own folder ({main}) moves forward only by a fast-forward, so a git alias that runs a command of its own is refused there."));
    }
    (REFUSED.contains(&git.verb.as_str()) && !only_looks(git)).then(|| format!(
        "The project's own folder ({main}) moves forward only by a fast-forward, so  git {}  is not run there from a task's worktree. Work and commit in this task's worktree, then run  git merge --ff-only  in the project's folder.",
        git.verb
    ))
}

fn judge(command: &str, mut place: Place, main: &str, shell: Shell, depth: usize) -> Option<String> {
    // What a Bash bracket changes ends with it: the place it was entered from comes back.
    let mut entered: Vec<(usize, Place)> = Vec::new();
    for Segment { words, inside, text } in segments(command, shell) {
        while entered.last().is_some_and(|(group, _)| !inside.contains(group)) { place = entered.pop()?.1; }
        if shell == Shell::Bash {
            for group in inside {
                if !entered.iter().any(|(open, _)| *open == group) { entered.push((group, place.clone())); }
            }
        }
        let mut words = without_redirects(words);
        if !place.take_names(&mut words, shell) { continue; }
        for word in &mut words { *word = place.expand(word, shell); }
        let (before, words) = command_of(&words);
        let Some(name) = words.first().map(|word| word.to_ascii_lowercase()) else { continue };
        if matches!(name.as_str(), "popd" | "pop-location") {
            if let Some(back) = place.stack.pop() { place.go(back); }
            continue;
        }
        if matches!(name.as_str(), "pushd" | "push-location") { place.stack.push(place.dir.clone()); }
        if let Some(to) = moved(words, &place, shell) { place.go(to); continue; }
        place.forget(words);
        if let Some((inner, inner_shell)) = handed(words, &text, shell).filter(|_| depth < SHELLS_DEEP) {
            let mut next_place = place.clone();
            if shell == Shell::PowerShell && inner_shell == Shell::Bash {
                if let Some(proj) = next_place.named.get("env:entomatica_project").cloned() {
                    next_place.named.entry("env:ENTOMATICA_PROJECT".to_owned()).or_insert(proj);
                }
            }
            if let Some(why) = judge(&inner, next_place, main, inner_shell, depth + 1) { return Some(why); }
        }
        let Some(git) = git(words, &before, &place, shell) else { continue };
        if let Some(why) = refused(&git, main) {
            if git.targets.iter().any(|target| in_main(target, main)) { return Some(why); }
        }
    }
    None
}

/// Why a session in a task's own worktree may not run this command, or None when it may.
/// `cwd` is the folder the command starts in and `main` the project's own folder.
pub(super) fn violation(command: &str, cwd: &str, main: &str, shell: Shell) -> Option<String> {
    let main = resolve("", main, shell);
    // A session is started with this name for the project's folder.
    let key = if shell == Shell::Bash { "env:ENTOMATICA_PROJECT" } else { "env:entomatica_project" };
    let named = BTreeMap::from([(key.to_owned(), main.clone())]);
    judge(command, Place { dir: resolve("", cwd, shell), named, ..Place::default() }, &main, shell, 0)
}
