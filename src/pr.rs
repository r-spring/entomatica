//! Pull requests and GitHub issues (F176, F191, F199): list, show, create and track pull
//! requests on GitHub (`gh`), GitLab (`glab`), Azure DevOps (`az`) and Bitbucket (REST API v2.0
//! through `curl`), read GitHub issues into a task's prompt, and tell a refused push to a
//! protected branch from any other refusal.
//!
//! Adapted in behaviour from `src/pr-provider.ts`, `src/github.ts` and
//! `src/pr-board.ts` (r-spring/entomatical `development/entomatica` at 1a7e7f0, GNU GPL version 3
//! by its LICENSE file). The Rust code is new: the host adapters, JSON normalisers, remote URL
//! parser and context formatters follow the original's rules; merging, checking out PR branches
//! and the review-comments dialog are not carried over.
//!
//! - Every program is started by its full path (`program::find`), never through a shell, and with
//!   `program::windowless` so a captured child opens no console window on Windows.
//! - Nothing here signs in, prompts or opens a browser: `GH_PROMPT_DISABLED`, `GLAB_NO_PROMPT`,
//!   `GIT_TERMINAL_PROMPT=0` and `GCM_INTERACTIVE=never` are set on every child.
//! - A Bitbucket credential is handed to `curl` only on its standard input (`--config -`). It is
//!   never put on a command line, written to disk, logged or serialised, and is redacted from any
//!   error text that echoes it.
//! - Remote URLs are reduced to host and path; credentials embedded in a remote are never shown.
use crate::program;
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(25);
pub const DEFAULT_LIMIT: u32 = 30;
pub const MAX_LIMIT: u32 = 100;
pub const MAX_PR_COMMENTS: usize = 25;
pub const MAX_ISSUE_COMMENTS: usize = 15;
pub const CONTEXT_MAX_CHARS: usize = 12_000;
/// What a description handed to a host's program on its command line is capped at.
pub const BODY_CAP: usize = 20_000;
const COMMENT_CAP: usize = 1_200;
const BITBUCKET_API: &str = "https://api.bitbucket.org/2.0/repositories";
/// The branch a task's work is on (`finish.rs`).
pub const TASK_BRANCH_PREFIX: &str = "entomatica/";

// ---------------------------------------------------------------------------------------------
// Hosts and remotes
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Host {
    Github,
    Gitlab,
    Azure,
    Bitbucket,
}

impl Host {
    pub fn parse(text: &str) -> Option<Host> {
        match text.trim().to_ascii_lowercase().as_str() {
            "github" | "gh" => Some(Host::Github),
            "gitlab" | "glab" => Some(Host::Gitlab),
            "azure" | "az" | "azure-devops" | "azuredevops" => Some(Host::Azure),
            "bitbucket" | "bb" => Some(Host::Bitbucket),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Host::Github => "GitHub",
            Host::Gitlab => "GitLab",
            Host::Azure => "Azure DevOps",
            Host::Bitbucket => "Bitbucket",
        }
    }
    /// "PR", or "MR" on GitLab.
    pub fn short_term(self) -> &'static str {
        if self == Host::Gitlab {
            "MR"
        } else {
            "PR"
        }
    }
    pub fn term(self) -> &'static str {
        if self == Host::Gitlab {
            "Merge Request"
        } else {
            "Pull Request"
        }
    }
    pub fn prefix(self) -> &'static str {
        if self == Host::Gitlab {
            "!"
        } else {
            "#"
        }
    }
    fn program(self) -> &'static str {
        match self {
            Host::Github => "gh",
            Host::Gitlab => "glab",
            Host::Azure => "az",
            Host::Bitbucket => {
                if cfg!(windows) {
                    "curl.exe"
                } else {
                    "curl"
                }
            }
        }
    }
    fn cli_label(self) -> &'static str {
        match self {
            Host::Github => "GitHub CLI (gh)",
            Host::Gitlab => "GitLab CLI (glab)",
            Host::Azure => "Azure CLI (az)",
            Host::Bitbucket => "curl (for Bitbucket)",
        }
    }
    fn auth_hint(self) -> &'static str {
        match self {
            Host::Github => "Run `gh auth login`.",
            Host::Gitlab => "Run `glab auth login`.",
            Host::Azure => "Run `az login` (and `az extension add --name azure-devops`).",
            Host::Bitbucket => {
                "Store a Bitbucket credential for git, or run with BITBUCKET_TOKEN (or BITBUCKET_USERNAME and BITBUCKET_APP_PASSWORD) set, for example through with-secrets."
            }
        }
    }
}

/// A repository on a host, from a remote's URL. It holds no credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoInfo {
    pub host: Host,
    pub hostname: String,
    pub name_with_owner: String,
    pub url: String,
    pub default_branch: String,
    pub remote: String,
    pub org: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub repo_name: String,
}

// Host and path of a remote URL (https, ssh://, git@host:path). None for a local path.
fn split_remote(raw: &str) -> Option<(String, String)> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(at) = t.find("://") {
        let scheme = &t[..at];
        if !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) || scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        let rest = &t[at + 3..];
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = host_port.split(':').next().unwrap_or("");
        return valid_hostname(host).then(|| (host.to_ascii_lowercase(), path.to_owned()));
    }
    // A Windows drive (C:\ or C:/) is a local path, not host:path.
    let b = t.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'\\' || b[2] == b'/') {
        return None;
    }
    let (before, path) = t.split_once(':')?;
    if before.contains('/') || before.contains('\\') {
        return None;
    }
    let host = before.rsplit_once('@').map_or(before, |(_, h)| h);
    valid_hostname(host).then(|| (host.to_ascii_lowercase(), path.to_owned()))
}

fn valid_hostname(host: &str) -> bool {
    !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

/// `encodeURIComponent`: everything but unreserved characters is escaped.
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The host and repository a remote URL names. `host_override` forces a host for a self-hosted
/// GitHub Enterprise or GitLab whose name does not say which it is.
pub fn parse_remote_url(raw: &str, host_override: Option<Host>, remote: &str) -> Option<RepoInfo> {
    let (hostname, path) = split_remote(raw)?;
    let mut path = path.trim_matches('/').to_owned();
    if path.to_ascii_lowercase().ends_with(".git") {
        path.truncate(path.len() - 4);
    }
    let path = path.trim_end_matches('/').to_owned();
    if path.is_empty() {
        return None;
    }
    let vs = hostname.ends_with(".visualstudio.com");
    if host_override == Some(Host::Azure) || hostname == "dev.azure.com" || hostname == "ssh.dev.azure.com" || vs {
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let lower: Vec<String> = segs.iter().map(|s| s.to_ascii_lowercase()).collect();
        let git_at = lower.iter().position(|s| s == "_git");
        let (org, project, repo) = if lower.first().map(String::as_str) == Some("v3") && segs.len() == 4 {
            (segs[1].to_owned(), segs[2].to_owned(), segs[3].to_owned())
        } else if vs {
            let org = hostname.strip_suffix(".visualstudio.com").unwrap_or(&hostname).to_owned();
            let segs: Vec<&str> = if lower.first().map(String::as_str) == Some("defaultcollection") { segs[1..].to_vec() } else { segs.clone() };
            match segs.as_slice() {
                [g, r] if g.eq_ignore_ascii_case("_git") => (org, (*r).to_owned(), (*r).to_owned()),
                [p, g, r] if g.eq_ignore_ascii_case("_git") => (org, (*p).to_owned(), (*r).to_owned()),
                _ => return None,
            }
        } else {
            match (git_at, segs.as_slice()) {
                (Some(2), [o, p, _, r]) => ((*o).to_owned(), (*p).to_owned(), (*r).to_owned()),
                (Some(1), [o, _, r]) => ((*o).to_owned(), (*r).to_owned(), (*r).to_owned()),
                (None, s) if s.len() >= 2 => (s[0].to_owned(), s[s.len() - 2].to_owned(), s[s.len() - 1].to_owned()),
                _ => return None,
            }
        };
        let (org, project, repo) = (percent_decode(&org), percent_decode(&project), percent_decode(&repo));
        if org.is_empty() || project.is_empty() || repo.is_empty() {
            return None;
        }
        return Some(RepoInfo {
            host: Host::Azure,
            hostname: "dev.azure.com".to_owned(),
            name_with_owner: format!("{org}/{project}/{repo}"),
            url: format!("https://dev.azure.com/{}/{}/_git/{}", percent_encode(&org), percent_encode(&project), percent_encode(&repo)),
            default_branch: "main".to_owned(),
            remote: remote.to_owned(),
            org,
            project: Some(project),
            repo_name: repo,
        });
    }
    let named = |word: &str| hostname.starts_with(&format!("{word}.")) || hostname.contains(&format!(".{word}."));
    let host = match host_override {
        Some(h) => h,
        None if named("github") => Host::Github,
        None if named("gitlab") => Host::Gitlab,
        None if hostname == "bitbucket.org" || hostname.ends_with(".bitbucket.org") => Host::Bitbucket,
        None => return None,
    };
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let repo = parts[parts.len() - 1].to_owned();
    let org = parts[..parts.len() - 1].join("/");
    let hostname = if hostname == "ssh.github.com" { "github.com".to_owned() } else { hostname };
    Some(RepoInfo {
        host,
        name_with_owner: format!("{org}/{repo}"),
        url: format!("https://{hostname}/{org}/{repo}"),
        hostname,
        default_branch: "main".to_owned(),
        remote: remote.to_owned(),
        org,
        project: None,
        repo_name: repo,
    })
}

/// A PR or MR number from a GitHub, GitLab, Azure DevOps or Bitbucket URL.
pub fn parse_pr_number_from_url(url: &str) -> Option<u64> {
    let lower = url.to_ascii_lowercase();
    for marker in ["/-/merge_requests/", "/pullrequest/", "/pull-requests/", "/pull/"] {
        if let Some(at) = lower.rfind(marker) {
            let digits: String = url[at + marker.len()..].chars().take_while(char::is_ascii_digit).collect();
            let rest = &url[at + marker.len() + digits.len()..];
            if !digits.is_empty() && (rest.is_empty() || rest.starts_with(['/', '?', '#'])) {
                return digits.parse().ok().filter(|n| *n > 0);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// F191: a push the remote refused because the branch is protected
// ---------------------------------------------------------------------------------------------

/// Whether git's words for a refused push say the remote protects the branch, so the work must go
/// in through a pull request: GitHub's GH006 and rule sets, GitLab's protected branches, Azure
/// DevOps' TF402455, Bitbucket's branch permissions, or a pre-receive refusal. A late push
/// (`[rejected] ... (fetch first)`, non-fast-forward), a checked-out branch on a non-bare remote,
/// and a secret-scanning block are not this, and opening a pull request would not help them.
pub fn is_protected_branch_push_error(stderr: &str) -> bool {
    let t = stderr.to_ascii_lowercase();
    let not_this = [
        "denycurrentbranch",
        "branch is currently checked out",
        "secret scanning",
        "push protection",
        "cannot contain secrets",
        "push declined due to repository rule violations: secret",
        "gh009",
        "gh001",
        "gh007",
        "private email",
        "large files",
        "file size limit",
        "shallow update",
        "update workflow",
        "workflow scope",
        "git lfs",
        "lfs error",
    ];
    if not_this.iter().any(|m| t.contains(m)) {
        return false;
    }
    let protected = [
        "gh006",
        "protected branch",
        "protected branches",
        "tf402455",
        "you must use a pull request",
        "must be made through a pull request",
        "changes must be made through a pull request",
        "branch permissions",
        "you can't push to",
        "not allowed to push code to protected",
        "not allowed to force push code to a protected",
    ];
    if protected.iter().any(|m| t.contains(m)) {
        return true;
    }
    // GH013 is GitHub's rule-set refusal; it is a protection unless it is about secrets (above).
    if t.contains("gh013") {
        return true;
    }
    t.contains("pre-receive hook declined")
}

/// What Finish says when the remote protects its main branch: push the task's branch and open a
/// pull request from it. Nothing is pushed or opened by this.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushSuggestion {
    pub kind: &'static str,
    pub remote: String,
    pub target: String,
    pub branch: String,
    pub message: String,
    pub commands: Vec<String>,
}

impl PushSuggestion {
    pub fn text(&self) -> String {
        format!("{}\n  {}", self.message, self.commands.join("\n  "))
    }
    pub fn json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

fn shell_arg(arg: &str) -> String {
    if !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@+".contains(c)) {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\"'\"'"))
    }
}

/// The suggestion for a push of `target` (a branch name, or `refs/heads/NAME`) to `remote` that
/// the remote refused as protected, for the task's `branch`.
pub fn protected_branch_suggestion(remote: &str, target: &str, branch: &str) -> PushSuggestion {
    let target = target.strip_prefix("refs/heads/").unwrap_or(target).to_owned();
    let (q_remote, q_branch, q_target) = (shell_arg(remote), shell_arg(branch), shell_arg(&target));
    if branch == target {
        let message = format!(
            "{remote} refused the push to {remote}/{target}: the branch is protected, so the work goes in through a pull request. Nothing was pushed. Create a branch first, push it, and open a pull request:"
        );
        return PushSuggestion {
            kind: "protected-branch",
            commands: vec![
                "git checkout -b <branch>".to_owned(),
                format!("git push -u {q_remote} <branch>"),
                format!("entomatica pr create --head <branch> --base {q_target}"),
            ],
            remote: remote.to_owned(),
            target,
            branch: branch.to_owned(),
            message,
        };
    }
    let message = format!(
        "{remote} refused the push to {remote}/{target}: the branch is protected, so the work goes in through a pull request. Nothing was pushed. Push the task's branch and open one with:"
    );
    PushSuggestion {
        kind: "protected-branch",
        commands: vec![
            format!("git push -u {q_remote} {q_branch}"),
            format!("entomatica pr create --head {q_branch} --base {q_target}"),
        ],
        remote: remote.to_owned(),
        target,
        branch: branch.to_owned(),
        message,
    }
}

// ---------------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorKind {
    NotInstalled,
    NotAuthenticated,
    NotSupportedRepo,
    Timeout,
    Unknown,
}

/// A failure a person can act on, in words that never include a credential.
#[derive(Clone, Debug)]
pub struct PrError {
    pub kind: ErrorKind,
    pub message: String,
}

impl fmt::Display for PrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for PrError {}

fn pr_error(kind: ErrorKind, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(PrError { kind, message: message.into() })
}

/// The kind of a failure, when it came from here. Unknown otherwise.
pub fn error_kind(error: &anyhow::Error) -> ErrorKind {
    error.downcast_ref::<PrError>().map_or(ErrorKind::Unknown, |e| e.kind)
}

/// Sorts a host program's complaint into what the person must do about it.
pub fn classify(host: Host, said: &str) -> PrError {
    let t = said.to_ascii_lowercase();
    let label = host.cli_label();
    let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if has(&["not recognized as an internal or external command", "command not found", "no such file or directory", "enoent"]) {
        return PrError { kind: ErrorKind::NotInstalled, message: format!("{label} is not installed or not on PATH.") };
    }
    if has(&["timed out"]) {
        return PrError { kind: ErrorKind::Timeout, message: format!("{label} timed out.") };
    }
    if has(&[
        "not logged into",
        "gh auth login",
        "glab auth login",
        "az login",
        "to get started with github cli",
        "authentication failed",
        "http 401",
        "401 unauthorized",
        "bad credentials",
        "must authenticate",
        "no oauth token",
        "no token provided",
        "invalid_token",
    ]) {
        return PrError { kind: ErrorKind::NotAuthenticated, message: format!("{label} is not signed in. {}", host.auth_hint()) };
    }
    if t.contains("azure-devops") && (t.contains("not installed") || t.contains("az extension add")) {
        return PrError {
            kind: ErrorKind::NotInstalled,
            message: "The Azure CLI azure-devops extension is not installed. Run `az extension add --name azure-devops`.".to_owned(),
        };
    }
    if has(&[
        "not a git repository",
        "none of the git remotes",
        "no git remotes found",
        "could not determine base repository",
        "could not resolve to a repository",
    ]) {
        return PrError { kind: ErrorKind::NotSupportedRepo, message: "This folder is not connected to a supported Git remote.".to_owned() };
    }
    let first = said.lines().map(str::trim).find(|l| !l.is_empty());
    PrError {
        kind: ErrorKind::Unknown,
        message: first.map_or_else(|| format!("{label} failed."), |l| format!("{label}: {l}")),
    }
}

// ---------------------------------------------------------------------------------------------
// Running programs
// ---------------------------------------------------------------------------------------------

/// Where each program is. A path left empty is looked for on PATH by `program::find`.
#[derive(Clone, Debug, Default)]
pub struct Tools {
    pub git: Option<PathBuf>,
    pub gh: Option<PathBuf>,
    pub glab: Option<PathBuf>,
    pub az: Option<PathBuf>,
    pub curl: Option<PathBuf>,
}

impl Tools {
    fn for_host(&self, host: Host) -> Result<PathBuf> {
        let given = match host {
            Host::Github => &self.gh,
            Host::Gitlab => &self.glab,
            Host::Azure => &self.az,
            Host::Bitbucket => &self.curl,
        };
        let name = given.as_ref().map_or_else(|| OsString::from(host.program()), |p| p.as_os_str().to_owned());
        program::find(&name).map_err(|_| pr_error(ErrorKind::NotInstalled, format!("{} is not installed or not on PATH.", host.cli_label())))
    }
    fn git(&self) -> Result<PathBuf> {
        let name = self.git.as_ref().map_or_else(|| OsString::from("git"), |p| p.as_os_str().to_owned());
        program::find(&name).map_err(|_| pr_error(ErrorKind::NotInstalled, "git is not installed or not on PATH."))
    }
}

/// What a captured program said and how it ended.
#[derive(Debug)]
pub struct Ran {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

// The Azure CLI on Windows is a batch file, which cannot be handed titles and descriptions
// safely. Its own Python is started instead, as the original does.
fn resolve_command(program: &Path, args: &[String]) -> Result<(PathBuf, Vec<String>)> {
    let batch = cfg!(windows)
        && program
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    if !batch {
        return Ok((program.to_owned(), args.to_vec()));
    }
    let stem = program.file_stem().and_then(OsStr::to_str).unwrap_or("");
    if stem.eq_ignore_ascii_case("az") {
        if let Some(python) = program.parent().and_then(Path::parent).map(|d| d.join("python.exe")) {
            if python.is_file() {
                let mut all = vec!["-IBm".to_owned(), "azure.cli".to_owned()];
                all.extend(args.iter().cloned());
                return Ok((python, all));
            }
        }
    }
    let (file, all) = program::line(program, args)?;
    Ok((PathBuf::from(file), all))
}

/// Runs a program captured, by its full path, without a console window, with `input` on its
/// standard input, and ends its tree after `timeout`.
pub fn run_captured(program: &Path, args: &[String], cwd: &Path, input: Option<&[u8]>, timeout: Duration) -> Result<Ran> {
    let (file, all) = resolve_command(program, args)?;
    let mut cmd = Command::new(&file);
    program::windowless(&mut cmd)
        .args(&all)
        .current_dir(cwd)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GLAB_NO_PROMPT", "1")
        .env("NO_PROMPT", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("NO_COLOR", "1")
        .env("AZURE_CORE_ONLY_SHOW_ERRORS", "true")
        .env("AZURE_CORE_NO_COLOR", "true")
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().with_context(|| format!("Could not start {}", file.display()))?;
    let writer = match (child.stdin.take(), input) {
        (Some(mut stdin), Some(bytes)) => {
            let bytes = bytes.to_vec();
            Some(thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
                let _ = stdin.flush();
            }))
        }
        _ => None,
    };
    let pipe = |r: Option<Box<dyn Read + Send>>| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = pipe(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = pipe(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            program::end_tree(&mut child, false);
            break child.wait()?;
        }
        thread::sleep(Duration::from_millis(15));
    };
    if let Some(w) = writer {
        let _ = w.join();
    }
    let stdout = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned();
    Ok(Ran { ok: status.success() && !timed_out, code: status.code(), stdout, stderr, timed_out })
}

/// A string as curl's config file reads it, quoted.
pub fn curl_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A credential. It shows as `[redacted]` and cannot be serialised.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(raw: impl Into<String>) -> Option<Secret> {
        let s = raw.into().trim().to_owned();
        (!s.is_empty() && !s.contains(['\n', '\r'])).then_some(Secret(s))
    }
    fn expose(&self) -> &str {
        &self.0
    }
}
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// How Bitbucket is signed in to.
#[derive(Clone, Debug)]
pub enum BitbucketAuth {
    Bearer(Secret),
    Basic { user: String, password: Secret },
}

impl BitbucketAuth {
    /// `BITBUCKET_TOKEN`, else `BITBUCKET_USERNAME` with `BITBUCKET_APP_PASSWORD`.
    pub fn from_env() -> Option<BitbucketAuth> {
        if let Some(token) = std::env::var("BITBUCKET_TOKEN").ok().and_then(Secret::new) {
            return Some(BitbucketAuth::Bearer(token));
        }
        let user = std::env::var("BITBUCKET_USERNAME").ok().filter(|u| !u.trim().is_empty())?;
        let password = std::env::var("BITBUCKET_APP_PASSWORD").ok().and_then(Secret::new)?;
        Some(BitbucketAuth::Basic { user: user.trim().to_owned(), password })
    }
    fn secret(&self) -> &str {
        match self {
            BitbucketAuth::Bearer(s) => s.expose(),
            BitbucketAuth::Basic { password, .. } => password.expose(),
        }
    }
    // Lines of curl config: on stdin only.
    fn config_lines(&self) -> String {
        match self {
            BitbucketAuth::Bearer(token) => format!("header = {}\n", curl_quote(&format!("Authorization: Bearer {}", token.expose()))),
            BitbucketAuth::Basic { user, password } => format!("user = {}\n", curl_quote(&format!("{user}:{}", password.expose()))),
        }
    }
}

fn redact(text: &str, secret: Option<&str>) -> String {
    match secret {
        Some(s) if s.len() >= 4 => text.replace(s, "[redacted]"),
        _ => text.to_owned(),
    }
}

// ---------------------------------------------------------------------------------------------
// What is read from a host
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub name: String,
    /// SUCCESS, FAILURE, PENDING or NEUTRAL.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub author: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub author: String,
    pub state: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrSummary {
    pub host: Host,
    pub number: u64,
    pub title: String,
    pub url: String,
    /// OPEN, CLOSED or MERGED.
    pub state: String,
    pub is_draft: bool,
    pub author: String,
    pub head_ref_name: String,
    pub base_ref_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// APPROVED, CHANGES_REQUESTED, REVIEW_REQUIRED or empty.
    pub review_decision: String,
    /// SUCCESS, FAILURE, PENDING or NONE.
    pub checks_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks_summary: Option<String>,
    /// MERGEABLE, CONFLICTING or UNKNOWN.
    pub mergeable: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment_count: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrDetail {
    #[serde(flatten)]
    pub summary: PrSummary,
    pub body: String,
    pub comments: Vec<Comment>,
    pub reviews: Vec<Review>,
    pub checks: Vec<Check>,
    pub files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueSummary {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: String,
    pub labels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueDetail {
    #[serde(flatten)]
    pub summary: IssueSummary,
    pub body: String,
    pub comments: Vec<Comment>,
    pub total_comments: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedPr {
    pub host: Host,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    /// An open pull request for the branch was there already and is what is returned.
    pub existing: bool,
    pub pushed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Commit {
    pub sha: String,
    pub subject: String,
}

/// What the Create PR form shows before anything is pushed or opened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub repo: RepoInfo,
    pub head: String,
    pub base: String,
    pub base_choices: Vec<String>,
    pub commits: Vec<Commit>,
    pub commit_count: usize,
    pub pushed: bool,
    pub unpushed_count: usize,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing_pr: Option<PrSummary>,
    pub proposed_title: String,
    pub proposed_body: String,
}

#[derive(Clone, Debug, Default)]
pub struct ListOptions {
    /// open (default), closed, merged or all.
    pub state: String,
    pub limit: u32,
    pub search: String,
}

#[derive(Clone, Debug, Default)]
pub struct CreateOptions {
    pub head: String,
    pub base: Option<String>,
    pub title: String,
    pub body: String,
    pub draft: bool,
    /// Push the head branch to the remote under its own name first.
    pub push: bool,
}

// JSON readers -------------------------------------------------------------------------------

fn text_at(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}
fn opt_text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}
fn num_at(v: &Value, key: &str) -> Option<u64> {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
}
fn list_at<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// A person's name from whatever shape a host gives it.
pub fn pick_author(raw: Option<&Value>) -> String {
    match raw {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
        Some(o @ Value::Object(_)) => ["login", "username", "displayName", "display_name", "nickname", "name", "uniqueName"]
            .iter()
            .find_map(|k| opt_text(o, k))
            .unwrap_or_else(|| "someone".to_owned()),
        _ => "someone".to_owned(),
    }
}

fn summarize_checks(checks: &[Check]) -> (String, Option<String>) {
    if checks.is_empty() {
        return ("NONE".to_owned(), None);
    }
    let count = |s: &str| checks.iter().filter(|c| c.status == s).count();
    let (failed, pending, passed, n) = (count("FAILURE"), count("PENDING"), count("SUCCESS"), checks.len());
    if failed > 0 {
        ("FAILURE".to_owned(), Some(format!("{failed} failed, {passed}/{n} passed")))
    } else if pending > 0 {
        ("PENDING".to_owned(), Some(format!("{pending} running, {passed}/{n} passed")))
    } else {
        ("SUCCESS".to_owned(), Some(format!("{passed}/{n} passed")))
    }
}

fn gh_check(raw: &Value) -> Check {
    let status = text_at(raw, "status").to_ascii_uppercase();
    let status = if status.is_empty() { text_at(raw, "state").to_ascii_uppercase() } else { status };
    let conc = text_at(raw, "conclusion").to_ascii_uppercase();
    let norm = if conc == "SUCCESS" || status == "SUCCESS" {
        "SUCCESS"
    } else if ["FAILURE", "ERROR", "TIMED_OUT", "CANCELLED", "ACTION_REQUIRED", "STARTUP_FAILURE"].contains(&conc.as_str())
        || status == "FAILURE"
        || status == "ERROR"
    {
        "FAILURE"
    } else if ["SKIPPED", "NEUTRAL", "STALE"].contains(&conc.as_str()) {
        "NEUTRAL"
    } else {
        "PENDING"
    };
    let name = ["name", "context", "workflowName"].iter().find_map(|k| opt_text(raw, k)).unwrap_or_else(|| "check".to_owned());
    let detail = if !conc.is_empty() { Some(conc.to_ascii_lowercase()) } else if !status.is_empty() { Some(status.to_ascii_lowercase()) } else { None };
    Check { name, status: norm.to_owned(), url: opt_text(raw, "detailsUrl").or_else(|| opt_text(raw, "targetUrl")), detail }
}

fn pr_state(s: &str) -> String {
    match s.to_ascii_uppercase().as_str() {
        "MERGED" | "COMPLETED" => "MERGED",
        "CLOSED" | "ABANDONED" | "DECLINED" | "SUPERSEDED" => "CLOSED",
        _ => "OPEN",
    }
    .to_owned()
}

pub fn normalize_github(raw: &Value) -> PrSummary {
    let checks: Vec<Check> = list_at(raw, "statusCheckRollup").iter().map(gh_check).collect();
    let (checks_state, checks_summary) = summarize_checks(&checks);
    let decision = text_at(raw, "reviewDecision").to_ascii_uppercase();
    let m = text_at(raw, "mergeable").to_ascii_uppercase();
    let comment_count = match raw.get("comments") {
        Some(Value::Array(a)) => Some(a.len() as u64),
        Some(o @ Value::Object(_)) => num_at(o, "totalCount"),
        _ => None,
    };
    PrSummary {
        host: Host::Github,
        number: num_at(raw, "number").unwrap_or(0),
        title: text_at(raw, "title"),
        url: text_at(raw, "url"),
        state: pr_state(&text_at(raw, "state")),
        is_draft: raw.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        author: pick_author(raw.get("author")),
        head_ref_name: text_at(raw, "headRefName"),
        base_ref_name: text_at(raw, "baseRefName"),
        updated_at: opt_text(raw, "updatedAt"),
        review_decision: if ["APPROVED", "CHANGES_REQUESTED", "REVIEW_REQUIRED"].contains(&decision.as_str()) { decision } else { String::new() },
        checks_state,
        checks_summary,
        mergeable: if m == "MERGEABLE" || m == "CONFLICTING" { m } else { "UNKNOWN".to_owned() },
        comment_count,
    }
}

fn gitlab_pipeline(raw: &Value) -> (String, Option<String>, Vec<Check>) {
    let Some(pipe) = raw.get("head_pipeline").filter(|p| p.is_object()).or_else(|| raw.get("pipeline").filter(|p| p.is_object())) else {
        return ("NONE".to_owned(), None, Vec::new());
    };
    let s = text_at(pipe, "status").to_ascii_lowercase();
    let status = match s.as_str() {
        "success" => "SUCCESS",
        "failed" | "canceled" | "cancelled" => "FAILURE",
        "running" | "pending" | "created" | "preparing" | "waiting_for_resource" => "PENDING",
        _ => "NEUTRAL",
    };
    let state = if status == "NEUTRAL" { "NONE" } else { status };
    let label = if s.is_empty() { "unknown" } else { s.as_str() };
    let check = Check {
        name: format!("Pipeline #{}", text_at(pipe, "id")).trim().to_owned(),
        status: status.to_owned(),
        url: opt_text(pipe, "web_url"),
        detail: Some(s.clone()),
    };
    (state.to_owned(), Some(format!("Pipeline {label}")), vec![check])
}

pub fn normalize_gitlab(raw: &Value) -> PrSummary {
    let ms = {
        let d = text_at(raw, "detailed_merge_status");
        if d.is_empty() { text_at(raw, "merge_status") } else { d }
    }
    .to_ascii_lowercase();
    let (checks_state, checks_summary, _) = gitlab_pipeline(raw);
    let title = text_at(raw, "title");
    let lt = title.to_ascii_lowercase();
    let flag = |k: &str| raw.get(k).and_then(Value::as_bool).unwrap_or(false);
    PrSummary {
        host: Host::Gitlab,
        number: num_at(raw, "iid").or_else(|| num_at(raw, "number")).unwrap_or(0),
        url: opt_text(raw, "web_url").unwrap_or_else(|| text_at(raw, "url")),
        state: match text_at(raw, "state").to_ascii_lowercase().as_str() {
            "merged" => "MERGED",
            "closed" => "CLOSED",
            _ => "OPEN",
        }
        .to_owned(),
        is_draft: flag("draft") || flag("work_in_progress") || lt.starts_with("draft:") || lt.starts_with("wip:"),
        title,
        author: pick_author(raw.get("author")),
        head_ref_name: text_at(raw, "source_branch"),
        base_ref_name: text_at(raw, "target_branch"),
        updated_at: opt_text(raw, "updated_at"),
        review_decision: if flag("approved") {
            "APPROVED".to_owned()
        } else if ms == "not_approved" {
            "REVIEW_REQUIRED".to_owned()
        } else {
            String::new()
        },
        checks_state,
        checks_summary,
        mergeable: if flag("has_conflicts") || ms.contains("conflict") {
            "CONFLICTING"
        } else if ms == "mergeable" || ms == "can_be_merged" {
            "MERGEABLE"
        } else {
            "UNKNOWN"
        }
        .to_owned(),
        comment_count: num_at(raw, "user_notes_count"),
    }
}

pub fn normalize_azure(raw: &Value, repo: &RepoInfo) -> PrSummary {
    let number = num_at(raw, "pullRequestId").or_else(|| num_at(raw, "number")).unwrap_or(0);
    let ms = text_at(raw, "mergeStatus").to_ascii_lowercase();
    let votes: Vec<i64> = list_at(raw, "reviewers").iter().map(|r| r.get("vote").and_then(Value::as_i64).unwrap_or(0)).collect();
    let branch = |k: &str| {
        let s = text_at(raw, k);
        s.strip_prefix("refs/heads/").unwrap_or(&s).to_owned()
    };
    PrSummary {
        host: Host::Azure,
        number,
        title: text_at(raw, "title"),
        url: format!("{}/pullrequest/{number}", repo.url),
        state: pr_state(&text_at(raw, "status")),
        is_draft: raw.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        author: pick_author(raw.get("createdBy")),
        head_ref_name: branch("sourceRefName"),
        base_ref_name: branch("targetRefName"),
        updated_at: opt_text(raw, "creationDate"),
        review_decision: if votes.iter().any(|v| *v <= -5) {
            "CHANGES_REQUESTED"
        } else if votes.iter().any(|v| *v >= 5) {
            "APPROVED"
        } else if !votes.is_empty() {
            "REVIEW_REQUIRED"
        } else {
            ""
        }
        .to_owned(),
        checks_state: "NONE".to_owned(),
        checks_summary: None,
        mergeable: match ms.as_str() {
            "conflicts" => "CONFLICTING",
            "succeeded" => "MERGEABLE",
            _ => "UNKNOWN",
        }
        .to_owned(),
        comment_count: None,
    }
}

pub fn normalize_bitbucket(raw: &Value) -> PrSummary {
    let parts = list_at(raw, "participants");
    let deep = |path: &[&str]| {
        let mut v = raw;
        for k in path {
            v = v.get(*k).unwrap_or(&Value::Null);
        }
        v.as_str().unwrap_or("").to_owned()
    };
    PrSummary {
        host: Host::Bitbucket,
        number: num_at(raw, "id").unwrap_or(0),
        title: text_at(raw, "title"),
        url: deep(&["links", "html", "href"]),
        state: pr_state(&text_at(raw, "state")),
        is_draft: raw.get("draft").and_then(Value::as_bool).unwrap_or(false),
        author: pick_author(raw.get("author")),
        head_ref_name: deep(&["source", "branch", "name"]),
        base_ref_name: deep(&["destination", "branch", "name"]),
        updated_at: opt_text(raw, "updated_on"),
        review_decision: if parts.iter().any(|p| text_at(p, "state").eq_ignore_ascii_case("changes_requested")) {
            "CHANGES_REQUESTED"
        } else if parts.iter().any(|p| p.get("approved").and_then(Value::as_bool).unwrap_or(false)) {
            "APPROVED"
        } else {
            ""
        }
        .to_owned(),
        checks_state: "NONE".to_owned(),
        checks_summary: None,
        mergeable: "UNKNOWN".to_owned(),
        comment_count: num_at(raw, "comment_count"),
    }
}

fn issue_summary(raw: &Value) -> IssueSummary {
    let labels = list_at(raw, "labels")
        .iter()
        .filter_map(|l| match l {
            Value::String(s) => Some(s.trim().to_owned()),
            o => opt_text(o, "name"),
        })
        .filter(|s| !s.is_empty())
        .collect();
    IssueSummary {
        number: num_at(raw, "number").unwrap_or(0),
        title: text_at(raw, "title"),
        url: text_at(raw, "url"),
        state: text_at(raw, "state"),
        labels,
        updated_at: opt_text(raw, "updatedAt"),
    }
}

fn comment_of(c: &Value, author_key: &str, time_key: &str) -> Comment {
    Comment {
        author: pick_author(c.get(author_key)),
        body: text_at(c, "body").trim().to_owned(),
        created_at: opt_text(c, time_key),
        path: None,
        line: None,
    }
}

/// The URL in a host program's output: the last line that looks like one of its PR links, else
/// the last link.
pub fn url_from_output(stdout: &str, marker: &str) -> String {
    let lines: Vec<&str> = stdout.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let link = |l: &&&str| (l.starts_with("https://") || l.starts_with("http://")) && !l.contains(char::is_whitespace);
    lines
        .iter()
        .rev()
        .filter(link)
        .find(|l| l.to_ascii_lowercase().contains(marker))
        .or_else(|| lines.iter().rev().find(link))
        .map(|l| (*l).to_owned())
        .unwrap_or_default()
}

fn parse_json(raw: &str, context: &str, host: Host) -> Result<Value> {
    serde_json::from_str(raw.trim()).map_err(|_| pr_error(ErrorKind::Unknown, format!("{} returned something that is not JSON for {context}.", host.label())))
}

fn clamp_limit(limit: u32) -> u32 {
    if limit == 0 {
        DEFAULT_LIMIT
    } else {
        limit.min(MAX_LIMIT)
    }
}

fn pick_branch_pr(prs: Vec<PrSummary>, branch: &str) -> Option<PrSummary> {
    let mine: Vec<PrSummary> = prs.into_iter().filter(|p| p.number > 0 && (p.head_ref_name.is_empty() || p.head_ref_name == branch)).collect();
    mine.iter().find(|p| p.state == "OPEN").cloned().or_else(|| mine.into_iter().next())
}

fn filter_search(prs: Vec<PrSummary>, search: &str) -> Vec<PrSummary> {
    let q = search.trim().to_lowercase();
    if q.is_empty() {
        return prs;
    }
    let n = q.trim_start_matches(['#', '!']);
    prs.into_iter()
        .filter(|p| p.title.to_lowercase().contains(&q) || p.head_ref_name.to_lowercase().contains(&q) || p.number.to_string() == n)
        .collect()
}

fn cap_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => text[..at].to_owned(),
        None => text.to_owned(),
    }
}

fn own(v: &str) -> String {
    v.to_owned()
}

fn is_bitbucket_cloud(hostname: &str) -> bool {
    let h = hostname.trim().to_ascii_lowercase();
    h == "bitbucket.org" || h.ends_with(".bitbucket.org")
}

// Conservative Windows CreateProcess UTF-16 command-line limit (real limit is 32,767).
const MAX_CMDLINE_UTF16: usize = 32_000;

/// Conservative estimate of Windows `CreateProcess` UTF-16 command-line length for `args`
/// (including Rust's quoting of spaces, quotes, and backslashes, plus `program_overhead`).
pub fn estimate_utf16_cmdline_len(args: &[String], program_overhead: usize) -> usize {
    let mut total = program_overhead;
    for arg in args {
        let needs_quotes = arg.is_empty() || arg.chars().any(|c| c == ' ' || c == '\t' || c == '"');
        total += 1;
        if needs_quotes {
            total += 2;
        }
        let mut backslashes = 0usize;
        for c in arg.chars() {
            match c {
                '\\' => {
                    backslashes += 1;
                    total += 1;
                }
                '"' => {
                    total += backslashes + 2;
                    backslashes = 0;
                }
                _ => {
                    backslashes = 0;
                    total += c.len_utf16();
                }
            }
        }
        if needs_quotes {
            total += backslashes;
        }
    }
    total
}

fn check_cmdline_budget(host: Host, body: &str, args: &[String]) -> Result<()> {
    let body_chars = body.chars().count();
    ensure!(
        body_chars <= BODY_CAP,
        "{} takes the pull request description on the command line (max {BODY_CAP} characters; got {body_chars}). Shorten it instead of truncating.",
        host.cli_label()
    );
    let overhead = if host == Host::Azure { 512 } else { 320 };
    let est = estimate_utf16_cmdline_len(args, overhead);
    ensure!(
        est <= MAX_CMDLINE_UTF16,
        "{} command line is too long for Windows (estimated {est} UTF-16 units, limit {MAX_CMDLINE_UTF16}). Shorten the title or description.",
        host.cli_label()
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The client
// ---------------------------------------------------------------------------------------------

/// One repository's host, reached through its program.
pub struct Client {
    pub project: PathBuf,
    pub repo: RepoInfo,
    tools: Tools,
    timeout: Duration,
    auth: Option<BitbucketAuth>,
}

impl Client {
    pub fn new(project: &Path, repo: RepoInfo, tools: Tools) -> Client {
        Client { project: project.to_owned(), repo, tools, timeout: DEFAULT_TIMEOUT, auth: None }
    }

    /// The host of `remote` in `project`, from `git remote get-url`. Asks the network nothing.
    pub fn detect(project: &Path, remote: &str, host_override: Option<Host>, tools: Tools) -> Result<Client> {
        ensure!(!remote.is_empty() && !remote.starts_with('-'), "Name a remote");
        let git = tools.git()?;
        let ran = run_captured(&git, &["remote".into(), "get-url".into(), "--".into(), remote.into()], project, None, Duration::from_secs(10))?;
        if !ran.ok {
            let said = ran.stderr.to_ascii_lowercase();
            if said.contains("not a git repository") {
                return Err(pr_error(ErrorKind::NotSupportedRepo, "This folder is not a Git repository."));
            }
            return Err(pr_error(ErrorKind::NotSupportedRepo, format!("This folder has no Git remote named {remote}.")));
        }
        let mut repo = parse_remote_url(ran.stdout.trim(), host_override, remote).ok_or_else(|| {
            pr_error(
                ErrorKind::NotSupportedRepo,
                format!("The remote {remote} is not on GitHub, GitLab, Azure DevOps or Bitbucket. Give --host for a self-hosted GitHub or GitLab."),
            )
        })?;
        let head = run_captured(&git, &["symbolic-ref".into(), "--short".into(), format!("refs/remotes/{remote}/HEAD")], project, None, Duration::from_secs(10));
        if let Ok(head) = head {
            if let Some(name) = head.stdout.trim().strip_prefix(&format!("{remote}/")).filter(|n| head.ok && !n.is_empty()) {
                repo.default_branch = name.to_owned();
            }
        }
        Ok(Client::new(project, repo, tools))
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Client {
        self.timeout = timeout;
        self
    }

    pub fn with_bitbucket_auth(mut self, auth: BitbucketAuth) -> Client {
        self.auth = Some(auth);
        self
    }

    fn host(&self) -> Host {
        self.repo.host
    }

    fn cli(&self, args: &[String], input: Option<&[u8]>) -> Result<String> {
        let host = self.host();
        let program = self.tools.for_host(host)?;
        let ran = run_captured(&program, args, &self.project, input, self.timeout)?;
        if ran.timed_out {
            return Err(pr_error(ErrorKind::Timeout, format!("{} timed out after {}s.", host.cli_label(), self.timeout.as_secs())));
        }
        if !ran.ok {
            let said = if ran.stderr.trim().is_empty() { ran.stdout.clone() } else { ran.stderr.clone() };
            return Err(anyhow::Error::new(classify(host, &said)));
        }
        Ok(ran.stdout)
    }

    fn cli_json(&self, args: &[String], context: &str, empty: &str) -> Result<Value> {
        let out = self.cli(args, None)?;
        parse_json(if out.trim().is_empty() { empty } else { &out }, context, self.host())
    }

    fn git(&self, args: &[&str]) -> Result<Ran> {
        let git = self.tools.git()?;
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        run_captured(&git, &args, &self.project, None, self.timeout)
    }

    fn git_text(&self, args: &[&str]) -> Option<String> {
        self.git(args).ok().filter(|r| r.ok).map(|r| r.stdout.trim().to_owned())
    }

    // `git credential fill` for the Bitbucket host, with no prompt. None when git has nothing.
    fn git_credential(&self) -> Option<BitbucketAuth> {
        let git = self.tools.git().ok()?;
        let host = if self.repo.hostname.is_empty() { "bitbucket.org" } else { self.repo.hostname.as_str() };
        let input = format!("protocol=https\nhost={host}\n\n");
        let ran = run_captured(&git, &["credential".into(), "fill".into()], &self.project, Some(input.as_bytes()), Duration::from_secs(5)).ok()?;
        if !ran.ok {
            return None;
        }
        let (mut user, mut pass) = (String::new(), None);
        for line in ran.stdout.lines() {
            if let Some(u) = line.strip_prefix("username=") {
                user = u.to_owned();
            } else if let Some(p) = line.strip_prefix("password=") {
                pass = Secret::new(p);
            }
        }
        Some(BitbucketAuth::Basic { user: (!user.is_empty()).then_some(user)?, password: pass? })
    }

    fn require_bitbucket_cloud(&self) -> Result<()> {
        if !is_bitbucket_cloud(&self.repo.hostname) {
            return Err(pr_error(
                ErrorKind::NotSupportedRepo,
                format!(
                    "Only Bitbucket Cloud (bitbucket.org) is supported; refusing to send credentials for {} to api.bitbucket.org.",
                    self.repo.hostname
                ),
            ));
        }
        Ok(())
    }

    /// A Bitbucket REST call through curl. The credential goes on curl's standard input only.
    fn bitbucket(&self, method: &str, api_path: &str, body: Option<&Value>) -> Result<Value> {
        self.require_bitbucket_cloud()?;
        let curl = self.tools.for_host(Host::Bitbucket)?;
        let auth = self.auth.clone().or_else(BitbucketAuth::from_env).or_else(|| self.git_credential());
        let url = format!("{BITBUCKET_API}/{}/{}{api_path}", percent_encode(&self.repo.org), percent_encode(&self.repo.repo_name));
        let mut config = String::with_capacity(512);
        config.push_str(&format!("url = {}\n", curl_quote(&url)));
        config.push_str(&format!("request = {}\n", curl_quote(method)));
        config.push_str("header = \"Accept: application/json\"\n");
        if let Some(a) = &auth {
            config.push_str(&a.config_lines());
        }
        if let Some(b) = body {
            config.push_str("header = \"Content-Type: application/json\"\n");
            config.push_str(&format!("data-raw = {}\n", curl_quote(&serde_json::to_string(b)?)));
        }
        let secs = self.timeout.as_secs().clamp(1, 300).to_string();
        let args: Vec<String> = [
            "--silent", "--show-error", "--proto", "=https", "--max-redirs", "0", "--max-time", secs.as_str(), "--config", "-", "--write-out", "\n%{http_code}",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let ran = run_captured(&curl, &args, &self.project, Some(config.as_bytes()), self.timeout + Duration::from_secs(5))?;
        let secret = auth.as_ref().map(BitbucketAuth::secret);
        if ran.timed_out {
            return Err(pr_error(ErrorKind::Timeout, "Bitbucket did not answer in time."));
        }
        if !ran.ok {
            let said = redact(ran.stderr.trim(), secret);
            return Err(pr_error(ErrorKind::Unknown, format!("curl could not reach Bitbucket: {}", said.lines().next().unwrap_or("no reason given"))));
        }
        let out = ran.stdout.trim_end_matches(['\r', '\n']);
        let (text, code) = out.rsplit_once('\n').unwrap_or(("", out));
        let status: u16 = code.trim().parse().map_err(|_| pr_error(ErrorKind::Unknown, "curl gave no HTTP status for Bitbucket."))?;
        if status == 401 || status == 403 {
            return Err(pr_error(ErrorKind::NotAuthenticated, format!("Bitbucket is not signed in. {}", Host::Bitbucket.auth_hint())));
        }
        if (300..400).contains(&status) {
            return Err(pr_error(ErrorKind::Unknown, format!("Bitbucket answered with a redirect ({status}), which is not followed so the credential stays here.")));
        }
        if !(200..300).contains(&status) {
            let said = redact(&cap_chars(text.trim(), 200), secret);
            return Err(pr_error(ErrorKind::Unknown, format!("Bitbucket API error (HTTP {status}): {said}")));
        }
        if text.trim().is_empty() {
            return Ok(json!({}));
        }
        parse_json(text, if api_path.is_empty() { "repository" } else { api_path }, Host::Bitbucket)
    }

    fn az_org(&self) -> Vec<String> {
        vec![format!("--org=https://dev.azure.com/{}", percent_encode(&self.repo.org)), "--output".into(), "json".into()]
    }
    fn az_project(&self) -> Vec<String> {
        let mut a = self.az_org();
        a.push(format!("--project={}", self.repo.project.clone().unwrap_or_default()));
        a
    }

    const GH_LIST_FIELDS: &'static str =
        "number,title,url,state,isDraft,author,headRefName,baseRefName,updatedAt,reviewDecision,statusCheckRollup,mergeable";

    /// Pull requests on the host, newest first as the host lists them.
    pub fn list(&self, o: &ListOptions) -> Result<Vec<PrSummary>> {
        let limit = clamp_limit(o.limit);
        let state = match o.state.as_str() {
            "closed" | "merged" | "all" => o.state.as_str(),
            _ => "open",
        };
        let search = o.search.trim();
        match self.host() {
            Host::Github => {
                let mut args = vec![own("pr"), own("list"), own("--state"), own(state), own("--limit"), limit.to_string(), own("--json"), own(Self::GH_LIST_FIELDS)];
                if !search.is_empty() {
                    args.push(format!("--search={search}"));
                }
                let v = self.cli_json(&args, "pr list", "[]")?;
                Ok(v.as_array().map_or_else(Vec::new, |a| a.iter().map(normalize_github).filter(|p| p.number > 0).collect()))
            }
            Host::Gitlab => {
                let mut args = vec![own("mr"), own("list"), own("-F"), own("json"), own("--per-page"), limit.to_string()];
                match state {
                    "closed" => args.push(own("--closed")),
                    "merged" => args.push(own("--merged")),
                    "all" => args.push(own("--all")),
                    _ => {}
                }
                if !search.is_empty() {
                    args.push(format!("--search={search}"));
                }
                let v = self.cli_json(&args, "mr list", "[]")?;
                Ok(v.as_array().map_or_else(Vec::new, |a| a.iter().map(normalize_gitlab).filter(|p| p.number > 0).collect()))
            }
            Host::Azure => {
                let status = match state {
                    "closed" => "abandoned",
                    "merged" => "completed",
                    "all" => "all",
                    _ => "active",
                };
                let mut args = vec![own("repos"), own("pr"), own("list"), format!("--repository={}", self.repo.repo_name), own("--status"), own(status), own("--top"), limit.to_string()];
                args.extend(self.az_project());
                let v = self.cli_json(&args, "pr list", "[]")?;
                let prs = v.as_array().map_or_else(Vec::new, |a| a.iter().map(|x| normalize_azure(x, &self.repo)).filter(|p| p.number > 0).collect());
                Ok(filter_search(prs, search))
            }
            Host::Bitbucket => {
                let states = match state {
                    "closed" => "&state=DECLINED&state=SUPERSEDED",
                    "merged" => "&state=MERGED",
                    "all" => "&state=OPEN&state=MERGED&state=DECLINED&state=SUPERSEDED",
                    _ => "&state=OPEN",
                };
                let target = limit as usize;
                let mut path = format!("/pullrequests?pagelen={}{states}", limit.min(50));
                let expected_prefix = format!(
                    "{BITBUCKET_API}/{}/{}/",
                    percent_encode(&self.repo.org),
                    percent_encode(&self.repo.repo_name)
                );
                let mut prs = Vec::new();
                for _ in 0..4 {
                    let v = self.bitbucket("GET", &path, None)?;
                    prs.extend(list_at(&v, "values").iter().map(normalize_bitbucket).filter(|p| p.number > 0));
                    if prs.len() >= target {
                        prs.truncate(target);
                        break;
                    }
                    let Some(next) = opt_text(&v, "next") else { break };
                    let Some(rest) = next.strip_prefix(&expected_prefix) else { break };
                    let next_path = format!("/{rest}");
                    if next_path == path {
                        break;
                    }
                    path = next_path;
                }
                Ok(filter_search(prs, search))
            }
        }
    }

    /// One pull request with its description, comments, reviews, checks and files.
    pub fn show(&self, number: u64) -> Result<PrDetail> {
        ensure!(number > 0, "Give a pull request number");
        let n = number.to_string();
        match self.host() {
            Host::Github => {
                let fields = format!("{},body,comments,reviews,files", Self::GH_LIST_FIELDS);
                let raw = self.cli_json(&[own("pr"), own("view"), n.clone(), own("--json"), fields], &format!("pr #{n}"), "")?;
                let summary = normalize_github(&raw);
                let all = list_at(&raw, "comments");
                let comments = all[all.len().saturating_sub(MAX_PR_COMMENTS)..].iter().map(|c| comment_of(c, "author", "createdAt")).collect();
                let reviews = list_at(&raw, "reviews")
                    .iter()
                    .map(|r| Review { author: pick_author(r.get("author")), state: text_at(r, "state"), body: text_at(r, "body").trim().to_owned() })
                    .collect();
                let files = list_at(&raw, "files")
                    .iter()
                    .filter_map(|f| opt_text(f, "path").or_else(|| f.as_str().map(str::to_owned)))
                    .collect();
                Ok(PrDetail {
                    body: text_at(&raw, "body"),
                    checks: list_at(&raw, "statusCheckRollup").iter().map(gh_check).collect(),
                    summary,
                    comments,
                    reviews,
                    files,
                })
            }
            Host::Gitlab => {
                let raw = self.cli_json(&[own("mr"), own("view"), n.clone(), own("--comments"), own("-F"), own("json")], &format!("mr !{n}"), "")?;
                let notes = if raw.get("Notes").is_some() { list_at(&raw, "Notes") } else { list_at(&raw, "notes") };
                let user: Vec<&Value> = notes
                    .iter()
                    .filter(|n| !n.get("system").and_then(Value::as_bool).unwrap_or(false) && !text_at(n, "body").trim().is_empty())
                    .collect();
                let comments = user[user.len().saturating_sub(MAX_PR_COMMENTS)..]
                    .iter()
                    .map(|n| {
                        let mut c = comment_of(n, "author", "created_at");
                        if let Some(pos) = n.get("position") {
                            c.path = opt_text(pos, "new_path");
                            c.line = num_at(pos, "new_line");
                        }
                        c
                    })
                    .collect();
                let files = list_at(&raw, "changes").iter().filter_map(|c| opt_text(c, "new_path").or_else(|| opt_text(c, "old_path"))).collect();
                Ok(PrDetail {
                    summary: normalize_gitlab(&raw),
                    body: text_at(&raw, "description"),
                    comments,
                    reviews: Vec::new(),
                    checks: gitlab_pipeline(&raw).2,
                    files,
                })
            }
            Host::Azure => {
                let mut args = vec![own("repos"), own("pr"), own("show"), format!("--id={n}")];
                args.extend(self.az_org());
                let raw = self.cli_json(&args, &format!("pr #{n}"), "")?;
                let mut checks = Vec::new();
                let mut pargs = vec![own("repos"), own("pr"), own("policy"), own("list"), format!("--id={n}")];
                pargs.extend(self.az_org());
                if let Ok(Value::Array(list)) = self.cli_json(&pargs, "pr policy list", "[]") {
                    for p in &list {
                        let st = text_at(p, "status").to_ascii_lowercase();
                        let name = p.pointer("/configuration/type/displayName").and_then(Value::as_str).unwrap_or("Policy").to_owned();
                        let status = match st.as_str() {
                            "approved" => "SUCCESS",
                            "rejected" | "broken" => "FAILURE",
                            _ => "PENDING",
                        };
                        checks.push(Check { name, status: status.to_owned(), url: None, detail: Some(st) });
                    }
                }
                let mut summary = normalize_azure(&raw, &self.repo);
                (summary.checks_state, summary.checks_summary) = summarize_checks(&checks);
                let reviews = list_at(&raw, "reviewers")
                    .iter()
                    .map(|r| {
                        let vote = r.get("vote").and_then(Value::as_i64).unwrap_or(0);
                        let state = if vote >= 5 { "APPROVED" } else if vote <= -5 { "CHANGES_REQUESTED" } else { "COMMENTED" };
                        Review { author: pick_author(Some(r)), state: state.to_owned(), body: String::new() }
                    })
                    .collect();
                Ok(PrDetail { summary, body: text_at(&raw, "description"), comments: Vec::new(), reviews, checks, files: Vec::new() })
            }
            Host::Bitbucket => {
                let raw = self.bitbucket("GET", &format!("/pullrequests/{n}"), None)?;
                let comments = self
                    .bitbucket("GET", &format!("/pullrequests/{n}/comments?pagelen={MAX_PR_COMMENTS}"), None)
                    .map(|v| {
                        list_at(&v, "values")
                            .iter()
                            .filter(|c| !c.get("deleted").and_then(Value::as_bool).unwrap_or(false))
                            .map(|c| Comment {
                                author: pick_author(c.get("user")),
                                body: c.pointer("/content/raw").and_then(Value::as_str).unwrap_or("").trim().to_owned(),
                                created_at: opt_text(c, "created_on"),
                                path: c.pointer("/inline/path").and_then(Value::as_str).map(str::to_owned),
                                line: c.pointer("/inline/to").and_then(Value::as_u64),
                            })
                            .filter(|c| !c.body.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(PrDetail {
                    summary: normalize_bitbucket(&raw),
                    body: text_at(&raw, "description"),
                    comments,
                    reviews: Vec::new(),
                    checks: Vec::new(),
                    files: Vec::new(),
                })
            }
        }
    }

    /// The pull request whose head is `branch`: an open one first, else the newest.
    pub fn find_for_branch(&self, branch: &str) -> Result<Option<PrSummary>> {
        let branch = branch.trim();
        ensure!(!branch.is_empty() && !branch.starts_with('-'), "Name a branch");
        let prs = match self.host() {
            Host::Github => {
                let args = [own("pr"), own("list"), format!("--head={branch}"), own("--state"), own("all"), own("--limit"), own("5"), own("--json"), own(Self::GH_LIST_FIELDS)];
                let v = self.cli_json(&args, "pr list", "[]")?;
                v.as_array().map_or_else(Vec::new, |a| a.iter().map(normalize_github).collect())
            }
            Host::Gitlab => {
                let args = [own("mr"), own("list"), format!("--source-branch={branch}"), own("--all"), own("-F"), own("json"), own("--per-page"), own("5")];
                let v = self.cli_json(&args, "mr list", "[]")?;
                v.as_array().map_or_else(Vec::new, |a| a.iter().map(normalize_gitlab).collect())
            }
            Host::Azure => {
                let mut args = vec![own("repos"), own("pr"), own("list"), format!("--repository={}", self.repo.repo_name), format!("--source-branch={branch}"), own("--status"), own("all"), own("--top"), own("5")];
                args.extend(self.az_project());
                let v = self.cli_json(&args, "pr list", "[]")?;
                v.as_array().map_or_else(Vec::new, |a| a.iter().map(|x| normalize_azure(x, &self.repo)).collect())
            }
            Host::Bitbucket => {
                let escaped = branch.replace('\\', "\\\\").replace('"', "\\\"");
                let q = percent_encode(&format!("source.branch.name=\"{escaped}\""));
                let v = self.bitbucket("GET", &format!("/pullrequests?q={q}&pagelen=5&state=OPEN&state=MERGED&state=DECLINED&state=SUPERSEDED"), None)?;
                list_at(&v, "values").iter().map(normalize_bitbucket).collect()
            }
        };
        Ok(pick_branch_pr(prs, branch))
    }

    /// Pushes `branch` to the remote under its own name and sets it to follow it there.
    pub fn push_branch(&self, branch: &str) -> Result<()> {
        ensure!(!branch.is_empty() && !branch.starts_with('-'), "Name a branch");
        let spec = format!("refs/heads/{branch}:refs/heads/{branch}");
        let ran = self.git(&["push", "-u", "--", &self.repo.remote, &spec])?;
        ensure!(ran.ok, "Git could not push {branch} to {}\n{}", self.repo.remote, ran.stderr.trim());
        Ok(())
    }

    /// Opens a pull request from `head`, or returns the open one there already. Pushes first only
    /// when asked.
    pub fn create(&self, o: &CreateOptions) -> Result<CreatedPr> {
        let head = o.head.trim();
        let title = o.title.replace(['\r', '\n'], " ").trim().to_owned();
        ensure!(!head.is_empty() && !head.starts_with('-'), "A head branch is required to create a pull request");
        ensure!(!title.is_empty(), "A title is required to create a pull request");
        let base = o.base.as_deref().map(str::trim).filter(|b| !b.is_empty());
        if let Some(b) = base {
            ensure!(!b.starts_with('-'), "The base branch cannot start with -");
            ensure!(b != head, "The head and base branches are the same ({head})");
        }
        if self.host() == Host::Bitbucket {
            self.require_bitbucket_cloud()?;
        }
        if o.push {
            self.push_branch(head)?;
        }
        if let Some(open) = self.find_for_branch(head)?.filter(|p| p.state == "OPEN") {
            return Ok(CreatedPr { host: self.host(), url: open.url, number: Some(open.number), existing: true, pushed: o.push });
        }
        let (url, number) = match self.host() {
            Host::Github => {
                let mut args = vec![own("pr"), own("create"), format!("--head={head}"), format!("--title={title}"), own("--body-file"), own("-")];
                if let Some(b) = base {
                    args.push(format!("--base={b}"));
                }
                if o.draft {
                    args.push(own("--draft"));
                }
                // The description goes on gh's standard input, so its length is not bound by a
                // command line.
                let out = self.cli(&args, Some(o.body.as_bytes()))?;
                let url = url_from_output(&out, "/pull/");
                let n = parse_pr_number_from_url(&url);
                (url, n)
            }
            Host::Gitlab => {
                let mut args = vec![own("mr"), own("create"), format!("--source-branch={head}"), format!("--title={title}"), format!("--description={}", o.body), own("--no-editor"), own("--yes")];
                if let Some(b) = base {
                    args.push(format!("--target-branch={b}"));
                }
                if o.draft {
                    args.push(own("--draft"));
                }
                check_cmdline_budget(Host::Gitlab, &o.body, &args)?;
                let out = self.cli(&args, None)?;
                let url = url_from_output(&out, "/-/merge_requests/");
                let n = parse_pr_number_from_url(&url);
                (url, n)
            }
            Host::Azure => {
                let mut args = vec![
                    own("repos"),
                    own("pr"),
                    own("create"),
                    format!("--repository={}", self.repo.repo_name),
                    format!("--source-branch={head}"),
                    format!("--title={title}"),
                    format!("--description={}", o.body),
                ];
                args.extend(self.az_project());
                if let Some(b) = base {
                    args.push(format!("--target-branch={b}"));
                }
                if o.draft {
                    args.extend([own("--draft"), own("true")]);
                }
                check_cmdline_budget(Host::Azure, &o.body, &args)?;
                let raw = self.cli_json(&args, "pr create", "")?;
                let n = num_at(&raw, "pullRequestId").filter(|n| *n > 0);
                (n.map_or_else(|| self.repo.url.clone(), |n| format!("{}/pullrequest/{n}", self.repo.url)), n)
            }
            Host::Bitbucket => {
                let mut payload = json!({ "title": title, "description": o.body, "source": { "branch": { "name": head } }, "draft": o.draft });
                if let Some(b) = base {
                    payload["destination"] = json!({ "branch": { "name": b } });
                }
                let raw = self.bitbucket("POST", "/pullrequests", Some(&payload))?;
                let url = raw.pointer("/links/html/href").and_then(Value::as_str).unwrap_or("").to_owned();
                (url, num_at(&raw, "id").filter(|n| *n > 0))
            }
        };
        ensure!(!url.is_empty(), "{} did not say where the new {} is", self.host().cli_label(), self.host().short_term());
        Ok(CreatedPr { host: self.host(), url, number, existing: false, pushed: o.push })
    }

    /// What Create PR would open from `head` (the checked-out branch when None) into `base` (the
    /// remote's default branch when None). Only reads.
    pub fn preview(&self, head: Option<&str>, base: Option<&str>) -> Result<Preview> {
        let head = match head.map(str::trim).filter(|h| !h.is_empty()) {
            Some(h) => h.to_owned(),
            None => self.git_text(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default(),
        };
        ensure!(!head.is_empty() && head != "HEAD", "No branch is checked out (HEAD is detached). Give --head BRANCH");
        ensure!(!head.starts_with('-'), "A branch cannot start with -");
        let base = base.map(str::trim).filter(|b| !b.is_empty()).unwrap_or(&self.repo.default_branch).to_owned();
        ensure!(!base.starts_with('-'), "A branch cannot start with -");
        let remote = self.repo.remote.clone();
        let mut warnings = Vec::new();
        let mut choices = vec![base.clone()];
        if base != self.repo.default_branch {
            choices.push(self.repo.default_branch.clone());
        }
        if let Some(refs) = self.git_text(&["for-each-ref", "--format=%(refname:short)", &format!("refs/remotes/{remote}")]) {
            for r in refs.lines().map(str::trim) {
                let Some(name) = r.strip_prefix(&format!("{remote}/")) else { continue };
                if name.is_empty() || name == "HEAD" || name == head || name.starts_with(TASK_BRANCH_PREFIX) || choices.iter().any(|c| c == name) {
                    continue;
                }
                choices.push(name.to_owned());
                if choices.len() >= 25 {
                    break;
                }
            }
        }
        let mut commits = Vec::new();
        let mut read = false;
        for from in [format!("{remote}/{base}"), base.clone()] {
            if let Some(log) = self.git_text(&["log", "--no-merges", "--format=%h%x09%s", "-n", "25", &format!("{from}..{head}"), "--"]) {
                commits = log
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| {
                        let (sha, subject) = l.split_once('\t').unwrap_or((l, ""));
                        Commit { sha: sha.trim().to_owned(), subject: subject.trim().to_owned() }
                    })
                    .collect();
                read = true;
                break;
            }
        }
        if !read {
            warnings.push(format!("Could not list the commits between {base} and {head}."));
        } else if commits.is_empty() {
            warnings.push(format!("{head} has no commits ahead of {base}."));
        }
        let remote_ref = format!("refs/remotes/{remote}/{head}");
        let pushed = self.git(&["show-ref", "--verify", "--quiet", &remote_ref]).map(|r| r.ok).unwrap_or(false);
        let unpushed = if pushed {
            self.git_text(&["rev-list", "--count", &format!("{remote}/{head}..{head}")]).and_then(|n| n.parse().ok()).unwrap_or(0)
        } else {
            commits.len()
        };
        if !pushed {
            warnings.push(format!("{head} is not on {remote} yet; Create PR pushes it when Push is ticked."));
        } else if unpushed > 0 {
            warnings.push(format!("{head} has {unpushed} commit{} not on {remote} yet.", if unpushed == 1 { "" } else { "s" }));
        }
        let existing_pr = match self.find_for_branch(&head) {
            Ok(found) => found,
            Err(e) => {
                warnings.push(format!("Could not look for an open {}: {e}", self.host().short_term()));
                None
            }
        };
        let proposed_title = commits.first().map(|c| c.subject.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| head.clone());
        let proposed_body = if commits.is_empty() {
            String::new()
        } else {
            format!(
                "## Commits\n\n{}",
                commits.iter().map(|c| format!("- `{}` {}", c.sha, if c.subject.is_empty() { "(no subject)" } else { c.subject.as_str() })).collect::<Vec<_>>().join("\n")
            )
        };
        Ok(Preview {
            repo: self.repo.clone(),
            commit_count: commits.len(),
            head,
            base,
            base_choices: choices,
            commits,
            pushed,
            unpushed_count: unpushed,
            warnings,
            existing_pr,
            proposed_title,
            proposed_body,
        })
    }

    fn require_github(&self) -> Result<()> {
        if self.host() != Host::Github {
            return Err(pr_error(
                ErrorKind::NotSupportedRepo,
                format!("Issue context reads GitHub issues; this repository is on {}.", self.host().label()),
            ));
        }
        Ok(())
    }

    /// GitHub issues: open ones by default.
    pub fn issues(&self, o: &ListOptions) -> Result<Vec<IssueSummary>> {
        self.require_github()?;
        let state = match o.state.as_str() {
            "closed" | "all" => o.state.as_str(),
            _ => "open",
        };
        let mut args: Vec<String> = ["issue", "list", "--state", state, "--limit"].iter().map(|s| (*s).to_owned()).collect();
        args.push(clamp_limit(o.limit).to_string());
        args.extend(["--json".to_owned(), "number,title,url,state,labels,updatedAt".to_owned()]);
        if !o.search.trim().is_empty() {
            args.push(format!("--search={}", o.search.trim()));
        }
        let v = self.cli_json(&args, "issue list", "[]")?;
        Ok(v.as_array().map_or_else(Vec::new, |a| a.iter().map(issue_summary).filter(|i| i.number > 0).collect()))
    }

    /// One GitHub issue with its newest comments.
    pub fn issue(&self, number: u64) -> Result<IssueDetail> {
        self.require_github()?;
        ensure!(number > 0, "Give an issue number");
        let args: Vec<String> = ["issue", "view", &number.to_string(), "--json", "number,title,body,url,state,labels,comments"].iter().map(|s| (*s).to_owned()).collect();
        let raw = self.cli_json(&args, &format!("issue #{number}"), "")?;
        let summary = issue_summary(&raw);
        ensure!(summary.number > 0, "GitHub issue #{number} could not be read");
        let all = list_at(&raw, "comments");
        let comments = all[all.len().saturating_sub(MAX_ISSUE_COMMENTS)..].iter().map(|c| comment_of(c, "author", "createdAt")).collect();
        Ok(IssueDetail { summary, body: text_at(&raw, "body"), comments, total_comments: all.len() })
    }
}

// ---------------------------------------------------------------------------------------------
// Context for a prompt
// ---------------------------------------------------------------------------------------------

/// `text` cut to `limit` characters, ending with a mark when it was cut.
pub fn truncate_text(text: &str, limit: usize) -> String {
    const MARK: &str = "\u{2026} (truncated)";
    if limit == 0 {
        return String::new();
    }
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mark = MARK.chars().count();
    if limit <= mark {
        return cap_chars(text, limit);
    }
    format!("{}{MARK}", cap_chars(text, limit - mark).trim_end())
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

// The newest lines that fit in `available`, oldest first, under a heading that says how many older
// ones were left out.
fn fit_newest_lines(lines: &[String], available: usize, heading: impl Fn(usize) -> String) -> String {
    if lines.is_empty() || available <= 32 {
        return String::new();
    }
    let mut kept: Vec<String> = Vec::new();
    let mut used = 0;
    for i in (0..lines.len()).rev() {
        let line = &lines[i];
        let h = chars(&heading(i));
        if h + used + 1 + chars(line) <= available {
            used += 1 + chars(line);
            kept.push(line.clone());
        } else {
            if kept.is_empty() {
                let space = available.saturating_sub(h + 1);
                if space > 20 {
                    kept.push(truncate_text(line, space));
                }
            }
            break;
        }
    }
    if kept.is_empty() {
        return String::new();
    }
    kept.reverse();
    let mut all = vec![heading(lines.len() - kept.len())];
    all.extend(kept);
    all.join("\n")
}

fn one_line(s: &str) -> String {
    s.split(['\r', '\n']).map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

fn append_description_and_lines(
    mut out: String,
    desc_prefix: &str,
    body: &str,
    min_remaining: usize,
    min_body: usize,
    reserve_frac: (usize, usize),
    reserve_cap: usize,
    lines: &[String],
    max_chars: usize,
    heading: impl Fn(usize) -> String,
) -> String {
    if chars(&out) >= max_chars {
        return truncate_text(&out, max_chars);
    }
    let remaining = max_chars.saturating_sub(chars(&out) + chars(desc_prefix));
    if remaining == 0 && min_remaining == 0 {
        return truncate_text(&out, max_chars);
    }
    if remaining > min_remaining {
        let reserve = if lines.is_empty() { 0 } else { (remaining * reserve_frac.0 / reserve_frac.1).min(reserve_cap) };
        let trimmed = body.trim();
        out.push_str(desc_prefix);
        out.push_str(&if trimmed.is_empty() {
            "(none)".to_owned()
        } else {
            truncate_text(trimmed, remaining.saturating_sub(reserve).max(min_body))
        });
    }
    if !lines.is_empty() {
        out.push_str(&fit_newest_lines(lines, max_chars.saturating_sub(chars(&out)), heading));
    }
    if chars(&out) > max_chars {
        truncate_text(&out, max_chars)
    } else {
        out
    }
}

/// A GitHub issue as a bounded block for a task's prompt (F176).
pub fn format_issue_context(d: &IssueDetail, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let i = &d.summary;
    let title = one_line(&i.title);
    let mut head = vec![
        format!("GitHub issue context (added by Entomatica from linked issue #{})", i.number),
        format!(
            "Issue: #{}{}{}",
            i.number,
            if title.is_empty() { String::new() } else { format!(" {title}") },
            if i.url.is_empty() { String::new() } else { format!(" ({})", i.url) }
        ),
    ];
    if !i.state.is_empty() {
        head.push(format!("State: {}", i.state));
    }
    if !i.labels.is_empty() {
        head.push(format!("Labels: {}", i.labels.join(", ")));
    }
    let older = d.total_comments.saturating_sub(d.comments.len());
    let lines: Vec<String> = d
        .comments
        .iter()
        .map(|c| {
            let meta = c.created_at.as_deref().map_or_else(|| c.author.clone(), |t| format!("{}, {}", c.author, t.get(..10).unwrap_or(t)));
            let b = c.body.replace("\r\n", "\n");
            format!("- {meta}: {}", truncate_text(if b.trim().is_empty() { "(empty)" } else { b.trim() }, COMMENT_CAP))
        })
        .collect();
    append_description_and_lines(head.join("\n"), "\nDescription:\n", &d.body, 0, 0, (2, 5), 4_000, &lines, max_chars, |omitted| {
        let total = older + omitted;
        format!("\n\nRecent comments, oldest first{}:", if total > 0 { format!(" ({total} older not shown)") } else { String::new() })
    })
}

/// A pull request as a bounded block for a task's prompt: `review` (read only) or `work`.
pub fn format_pr_context(d: &PrDetail, review: bool, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let p = &d.summary;
    let (term, prefix) = (p.host.term(), p.host.prefix());
    let intro = if review {
        format!("Review this {term} read-only. Do not push or change the remote; report findings.")
    } else {
        format!("Work on this {term}: address the review feedback and failing checks below.")
    };
    let title = one_line(&p.title);
    let mut meta = vec![
        format!(
            "{term}: {prefix}{}{}{}",
            p.number,
            if title.is_empty() { String::new() } else { format!(" {title}") },
            if p.url.is_empty() { String::new() } else { format!(" ({})", p.url) }
        ),
        format!("Host: {} \u{b7} Author: {} \u{b7} Branch: {} \u{2192} {}", p.host.label(), p.author, p.head_ref_name, p.base_ref_name),
        format!(
            "State: {}{}{}",
            if p.is_draft { "DRAFT" } else { p.state.as_str() },
            if p.review_decision.is_empty() { String::new() } else { format!(" \u{b7} Review: {}", p.review_decision) },
            p.checks_summary.as_deref().map_or_else(String::new, |c| format!(" \u{b7} Checks: {c}"))
        ),
    ];
    if p.mergeable == "CONFLICTING" {
        meta.push("Mergeable: CONFLICTING (has merge conflicts with the base branch)".to_owned());
    }
    let mut parts = vec![intro, String::new(), meta.join("\n")];
    let failing: Vec<&Check> = d.checks.iter().filter(|c| c.status == "FAILURE").collect();
    if !failing.is_empty() {
        parts.push(String::new());
        parts.push("Failing checks:".to_owned());
        for c in failing {
            parts.push(format!(
                "- {}{}{}",
                c.name,
                c.detail.as_deref().map_or_else(String::new, |d| format!(" ({d})")),
                c.url.as_deref().map_or_else(String::new, |u| format!(" {u}"))
            ));
        }
    }
    if !d.files.is_empty() {
        let shown: Vec<String> = d.files.iter().take(40).map(|f| format!("- {f}")).collect();
        let more = if d.files.len() > 40 { format!("\n (+{} more)", d.files.len() - 40) } else { String::new() };
        parts.push(String::new());
        parts.push(format!("Changed files ({}):\n{}{more}", d.files.len(), shown.join("\n")));
    }
    let mut feedback: Vec<String> =
        d.reviews.iter().filter(|r| !r.body.is_empty()).map(|r| format!("- [Review {}] {}: {}", r.state, r.author, truncate_text(&r.body.replace("\r\n", "\n"), COMMENT_CAP))).collect();
    feedback.extend(d.comments.iter().map(|c| {
        let at = c.created_at.as_deref().map_or_else(String::new, |t| format!(", {}", t.get(..10).unwrap_or(t)));
        let place = c.path.as_deref().map_or_else(String::new, |p| format!(" ({p}{})", c.line.map_or_else(String::new, |l| format!(":{l}"))));
        format!("- {}{at}{place}: {}", c.author, truncate_text(&c.body.replace("\r\n", "\n"), COMMENT_CAP))
    }));
    append_description_and_lines(parts.join("\n"), "\n\nDescription:\n", &d.body, 40, 80, (1, 2), 5_000, &feedback, max_chars, |omitted| {
        format!("\n\nReview comments{}:", if omitted > 0 { format!(" ({omitted} older not shown)") } else { String::new() })
    })
}

/// The context block for GitHub issue `number` of `project`'s origin, for a task's first prompt.
pub fn issue_prompt_context(project: &Path, number: u64) -> Result<String> {
    let client = Client::detect(project, "origin", None, Tools::default())?;
    Ok(format_issue_context(&client.issue(number)?, CONTEXT_MAX_CHARS))
}

// ---------------------------------------------------------------------------------------------
// The command line: `entomatica pr ...` and `entomatica issues ...`
// ---------------------------------------------------------------------------------------------

struct Args {
    positional: Vec<String>,
    values: Vec<(String, String)>,
    switches: Vec<String>,
}

impl Args {
    fn parse(args: &[OsString], valued: &[&str], switches: &[&str]) -> Result<Args> {
        let mut out = Args { positional: Vec::new(), values: Vec::new(), switches: Vec::new() };
        let mut it = args.iter();
        while let Some(raw) = it.next() {
            let a = raw.to_str().context("An argument is not valid Unicode")?;
            if let Some(name) = a.strip_prefix("--") {
                let (name, inline) = match name.split_once('=') {
                    Some((n, v)) => (n, Some(v.to_owned())),
                    None => (name, None),
                };
                if valued.contains(&name) {
                    let v = match inline {
                        Some(v) => v,
                        None => it.next().and_then(|v| v.to_str()).with_context(|| format!("--{name} needs a value"))?.to_owned(),
                    };
                    out.values.push((name.to_owned(), v));
                } else if switches.contains(&name) && inline.is_none() {
                    out.switches.push(name.to_owned());
                } else {
                    bail!("Unknown option --{name}");
                }
            } else {
                out.positional.push(a.to_owned());
            }
        }
        Ok(out)
    }
    fn get(&self, name: &str) -> Option<String> {
        self.values.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.clone())
    }
    fn has(&self, name: &str) -> bool {
        self.switches.iter().any(|s| s == name)
    }
    fn number(&self, usage: &str) -> Result<u64> {
        let n = self.positional.first().with_context(|| format!("Usage: {usage}"))?;
        n.trim_start_matches(['#', '!']).parse().ok().filter(|n| *n > 0).with_context(|| format!("{n} is not a number. Usage: {usage}"))
    }
    fn limit(&self) -> Result<u32> {
        self.get("limit").map_or(Ok(DEFAULT_LIMIT), |l| l.parse().ok().filter(|n| *n > 0).with_context(|| format!("--limit {l} is not a whole number")))
    }
    fn max_chars(&self) -> Result<usize> {
        self.get("max-chars")
            .map_or(Ok(CONTEXT_MAX_CHARS), |m| m.parse().ok().filter(|n| *n > 0).with_context(|| format!("--max-chars {m} is not a positive whole number")))
    }
    fn client(&self, project: &Path) -> Result<Client> {
        let host = match self.get("host") {
            Some(h) if h != "auto" => Some(Host::parse(&h).with_context(|| format!("--host {h}: use github, gitlab, azure or bitbucket"))?),
            _ => None,
        };
        Client::detect(project, &self.get("remote").unwrap_or_else(|| "origin".to_owned()), host, Tools::default())
    }
}

fn json_out(v: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn summary_line(p: &PrSummary) -> String {
    let state = if p.state == "OPEN" && p.is_draft { "Draft".to_owned() } else { format!("{}{}", &p.state[..1], p.state[1..].to_lowercase()) };
    let mut extra = Vec::new();
    match p.review_decision.as_str() {
        "APPROVED" => extra.push("approved"),
        "CHANGES_REQUESTED" => extra.push("changes requested"),
        "REVIEW_REQUIRED" => extra.push("review needed"),
        _ => {}
    }
    match p.checks_state.as_str() {
        "SUCCESS" => extra.push("checks passed"),
        "FAILURE" => extra.push("checks failing"),
        "PENDING" => extra.push("checks running"),
        _ => {}
    }
    if p.mergeable == "CONFLICTING" {
        extra.push("conflicts");
    }
    format!(
        "{}{:<5} {:<6} {}  ({} \u{2192} {}){}  {}",
        p.host.prefix(),
        p.number,
        state,
        one_line(&p.title),
        p.head_ref_name,
        p.base_ref_name,
        if extra.is_empty() { String::new() } else { format!(" [{}]", extra.join(", ")) },
        p.url
    )
}

const PR_USAGE: &str = "entomatica pr list|show|create|status|preview [--remote NAME] [--host github|gitlab|azure|bitbucket] [--json]";

/// `entomatica pr ...`. `project` is the board's main folder. Only `create` writes to the remote,
/// and only `create --push` pushes.
pub fn run_pr(project: &Path, args: &[OsString]) -> Result<u8> {
    let sub = args.first().and_then(|s| s.to_str()).unwrap_or("list").to_owned();
    let rest = if args.is_empty() { args } else { &args[1..] };
    let common = ["remote", "host"];
    match sub.as_str() {
        "list" => {
            let a = Args::parse(rest, &[&common[..], &["state", "limit", "search"][..]].concat(), &["json"])?;
            let client = a.client(project)?;
            let prs = client.list(&ListOptions { state: a.get("state").unwrap_or_default(), limit: a.limit()?, search: a.get("search").unwrap_or_default() })?;
            if a.has("json") {
                json_out(&json!({ "repo": client.repo, "prs": prs }))?;
            } else if prs.is_empty() {
                println!("No {}s match on {} {}.", client.repo.host.short_term(), client.repo.host.label(), client.repo.name_with_owner);
            } else {
                for p in &prs {
                    println!("{}", summary_line(p));
                }
            }
        }
        "show" => {
            let a = Args::parse(rest, &[&common[..], &["max-chars"][..]].concat(), &["json", "context", "review"])?;
            let n = a.number("entomatica pr show N [--json] [--context [--review]]")?;
            let max = a.max_chars()?;
            let client = a.client(project)?;
            let d = client.show(n)?;
            if a.has("context") {
                let block = format_pr_context(&d, a.has("review"), max);
                if a.has("json") {
                    json_out(&json!({ "repo": client.repo, "number": n, "context": block }))?;
                } else {
                    println!("{block}");
                }
            } else if a.has("json") {
                json_out(&json!({ "repo": client.repo, "pr": d }))?;
            } else {
                println!("{}\n\n{}", summary_line(&d.summary), d.body.trim());
            }
        }
        "status" => {
            let a = Args::parse(rest, &[&common[..], &["head", "task"][..]].concat(), &["json"])?;
            let client = a.client(project)?;
            let head = head_of(&a, &client)?;
            let pr = client.find_for_branch(&head)?;
            if a.has("json") {
                json_out(&json!({ "repo": client.repo, "head": head, "pr": pr }))?;
            } else {
                match &pr {
                    Some(p) => println!("{}", summary_line(p)),
                    None => println!("No {} for {head} on {}.", client.repo.host.short_term(), client.repo.host.label()),
                }
            }
        }
        "preview" => {
            let a = Args::parse(rest, &[&common[..], &["head", "task", "base"][..]].concat(), &["json"])?;
            let client = a.client(project)?;
            let head = if a.get("head").is_some() || a.get("task").is_some() { Some(head_of(&a, &client)?) } else { None };
            let p = client.preview(head.as_deref(), a.get("base").as_deref())?;
            if a.has("json") {
                json_out(&p)?;
            } else {
                println!("{} \u{b7} {} \u{b7} {} \u{2192} {} ({} commit{})", p.repo.host.label(), p.repo.name_with_owner, p.head, p.base, p.commit_count, if p.commit_count == 1 { "" } else { "s" });
                for c in &p.commits {
                    println!("  {} {}", c.sha, c.subject);
                }
                for w in &p.warnings {
                    println!("! {w}");
                }
                if let Some(e) = &p.existing_pr {
                    println!("Already open: {}", summary_line(e));
                }
            }
        }
        "create" => {
            let a = Args::parse(rest, &[&common[..], &["head", "task", "base", "title", "body", "body-file"][..]].concat(), &["json", "draft", "push"])?;
            let client = a.client(project)?;
            let head = head_of(&a, &client)?;
            let title = a.get("title").context("Give --title T")?;
            let body = match (a.get("body"), a.get("body-file")) {
                (Some(_), Some(_)) => bail!("Give --body or --body-file, not both"),
                (Some(b), None) => b,
                (None, Some(f)) if f == "-" => {
                    let mut s = String::new();
                    std::io::stdin().read_to_string(&mut s)?;
                    s
                }
                (None, Some(f)) => std::fs::read_to_string(&f).with_context(|| format!("Could not read {f}"))?,
                (None, None) => String::new(),
            };
            let made = client.create(&CreateOptions { head, base: a.get("base"), title, body, draft: a.has("draft"), push: a.has("push") })?;
            if a.has("json") {
                json_out(&made)?;
            } else if made.existing {
                println!("{} {} already open: {}", made.host.short_term(), made.number.map_or_else(String::new, |n| format!("{}{n}", made.host.prefix())), made.url);
            } else {
                println!("Opened {} {}", made.host.short_term(), made.url);
            }
        }
        "help" | "--help" | "-h" => println!("{PR_USAGE}"),
        other => bail!("Unknown pr subcommand {other}. Usage: {PR_USAGE}"),
    }
    Ok(0)
}

fn head_of(a: &Args, client: &Client) -> Result<String> {
    if let Some(h) = a.get("head") {
        return Ok(h);
    }
    if let Some(t) = a.get("task") {
        let id: u32 = t.trim_start_matches('#').parse().with_context(|| format!("--task {t} is not a task number"))?;
        return Ok(format!("{TASK_BRANCH_PREFIX}{id}"));
    }
    client
        .git_text(&["rev-parse", "--abbrev-ref", "HEAD"])
        .filter(|h| !h.is_empty() && h != "HEAD")
        .context("No branch is checked out (HEAD is detached). Give --head BRANCH or --task ID")
}

const ISSUES_USAGE: &str = "entomatica issues [list] [--state open|closed|all] [--limit N] [--search Q] [--json] | issues show N [--json] [--context]";

/// `entomatica issues ...`: GitHub issues of the board's origin, read with `gh`.
pub fn run_issues(project: &Path, args: &[OsString]) -> Result<u8> {
    let first = args.first().and_then(|s| s.to_str()).unwrap_or("");
    let (sub, rest) = match first {
        "list" | "show" | "help" => (first, &args[1..]),
        _ => ("list", args),
    };
    match sub {
        "list" => {
            let a = Args::parse(rest, &["remote", "host", "state", "limit", "search"], &["json"])?;
            let client = a.client(project)?;
            let issues = client.issues(&ListOptions { state: a.get("state").unwrap_or_default(), limit: a.limit()?, search: a.get("search").unwrap_or_default() })?;
            if a.has("json") {
                json_out(&json!({ "repo": client.repo, "issues": issues }))?;
            } else if issues.is_empty() {
                println!("No issues match on {}.", client.repo.name_with_owner);
            } else {
                for i in &issues {
                    println!(
                        "#{:<5} {:<6} {}{}  {}",
                        i.number,
                        i.state.to_lowercase(),
                        one_line(&i.title),
                        if i.labels.is_empty() { String::new() } else { format!(" [{}]", i.labels.join(", ")) },
                        i.url
                    );
                }
            }
        }
        "show" => {
            let a = Args::parse(rest, &["remote", "host", "max-chars"], &["json", "context"])?;
            let n = a.number("entomatica issues show N [--json] [--context]")?;
            let max = a.max_chars()?;
            let client = a.client(project)?;
            let d = client.issue(n)?;
            if a.has("context") {
                let block = format_issue_context(&d, max);
                if a.has("json") {
                    json_out(&json!({ "number": n, "context": block }))?;
                } else {
                    println!("{block}");
                }
            } else if a.has("json") {
                json_out(&d)?;
            } else {
                println!("#{} {}\n{}\n\n{}", d.summary.number, one_line(&d.summary.title), d.summary.url, d.body.trim());
            }
        }
        _ => println!("{ISSUES_USAGE}"),
    }
    Ok(0)
}
